use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rbx_dom_weak::{InstanceBuilder, WeakDom, ustr};
use rbx_types::{CFrame, Ref, Variant};
use serde_json::json;

use crate::catalog::{CanonicalPrefab, PrefabCatalog, find_cycle_reachable_from};
use crate::cframe::{inverse_cframe, mul_cframe};
use crate::config::TotemConfig;
use crate::diagnostics::{CommandOutcome, Diagnostic, EXIT_DIRTY_CHILD, EXIT_FAILURE};
use crate::dom::{
    TOTEM_CHILD_HASH_ATTR, WriteStatus, clear_children, clone_children_into,
    find_cross_boundary_nested_refs, find_instance_by_path, get_attr_string, get_attributes,
    get_cframe, get_prefab_id_attr, get_tags, get_world_pivot_data, insert_totem_pivot_stub,
    is_base_part, is_collapsed_pivot_stub, prefab_id_to_path, read_binary_file,
    remap_instance_refs, resolve_model_pivot, serialize_binary_to_bytes, set_model_world_pivot,
    sorted_dedup_tags, strip_unique_ids, validate_prefab_id, write_binary_file_atomic,
};
use crate::error::TotemError;
use crate::hash::{
    compute_child_hash_with_attr, diff_model_against_canonical_with_attr, quantized_variant_eq,
};
use crate::validate::validate_dom_in_memory;

#[derive(Debug, Clone)]
pub struct PromoteOptions {
    pub input: PathBuf,
    pub instance: String,
    pub id: Option<String>,
    pub keep_root_overrides: bool,
    pub dry_run: bool,
}

pub fn promote(opts: &PromoteOptions, config: &TotemConfig) -> CommandOutcome {
    if let Err(err) = config.validate_ranges() {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "promote",
            json!({}),
            vec![Diagnostic::error(
                "CONFIG_ERROR",
                String::new(),
                err.to_string(),
            )],
        );
    }

    let dom = match read_binary_file(&opts.input) {
        Ok(dom) => dom,
        Err(err) => {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "promote",
                json!({}),
                vec![Diagnostic::error(
                    "INPUT_READ_ERROR",
                    opts.input.display().to_string(),
                    err.to_string(),
                )],
            );
        }
    };

    let target_ref = match find_instance_by_path(&dom, &opts.instance) {
        Ok(r) => r,
        Err(err) => {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "promote",
                json!({}),
                vec![Diagnostic::error(
                    "INSTANCE_NOT_FOUND",
                    opts.instance.clone(),
                    err.to_string(),
                )],
            );
        }
    };

    let Some(target_inst) = dom.get_by_ref(target_ref) else {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "promote",
            json!({}),
            vec![Diagnostic::error(
                "INSTANCE_NOT_FOUND",
                opts.instance.clone(),
                "target instance missing".to_string(),
            )],
        );
    };
    if target_inst.class != "Model" {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "promote",
            json!({}),
            vec![Diagnostic::error(
                "INVALID_TARGET_CLASS",
                opts.instance.clone(),
                format!(
                    "promote target '{}' must be a Model, found '{}'",
                    opts.instance, target_inst.class
                ),
            )],
        );
    }

    let target_prefab_id = if let Some(explicit_id) = &opts.id {
        if let Err(err) = validate_prefab_id(explicit_id) {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "promote",
                json!({}),
                vec![Diagnostic::error(
                    "INVALID_PREFAB_ID",
                    opts.instance.clone(),
                    err.to_string(),
                )],
            );
        }
        explicit_id.clone()
    } else {
        match get_prefab_id_attr(target_inst, &config.attribute_name) {
            Ok(Some(id)) => id.to_string(),
            Ok(None) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "promote",
                    json!({}),
                    vec![Diagnostic::error(
                        "MISSING_PREFAB_ID",
                        opts.instance.clone(),
                        format!(
                            "target Model '{}' has no '{}' attribute and --id was not specified",
                            opts.instance, config.attribute_name
                        ),
                    )],
                );
            }
            Err(err) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "promote",
                    json!({}),
                    vec![Diagnostic::error(
                        "INVALID_PREFAB_ID",
                        opts.instance.clone(),
                        err.to_string(),
                    )],
                );
            }
        }
    };

    let prefab_dir = config.resolved_prefab_dir();
    let output_path = match prefab_id_to_path(&prefab_dir, &target_prefab_id) {
        Ok(p) => p,
        Err(err) => {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "promote",
                json!({}),
                vec![Diagnostic::error(
                    "INVALID_PREFAB_ID",
                    opts.instance.clone(),
                    err.to_string(),
                )],
            );
        }
    };

    match find_cross_boundary_nested_refs(&dom, target_ref, &config.attribute_name) {
        Ok(cross) if !cross.is_empty() => {
            let diags = cross
                .into_iter()
                .map(|c| {
                    Diagnostic::error(
                        "EXTERNAL_REF_ERROR",
                        format!("{}.{}", c.instance_path, c.property_name),
                        format!(
                            "Ref target {} crosses nested prefab boundary during promote",
                            c.target_ref
                        ),
                    )
                })
                .collect();
            return CommandOutcome::failure(EXIT_FAILURE, "promote", json!({}), diags);
        }
        Ok(_) => {}
        Err(err) => {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "promote",
                json!({}),
                vec![Diagnostic::error(
                    "INVALID_PREFAB_ID",
                    opts.instance.clone(),
                    err.to_string(),
                )],
            );
        }
    }

    let direct_nested_ids =
        match collect_direct_nested_ids(&dom, target_ref, target_ref, &config.attribute_name) {
            Ok(ids) => ids,
            Err(err) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "promote",
                    json!({}),
                    vec![Diagnostic::error(
                        "INVALID_PREFAB_ID",
                        opts.instance.clone(),
                        err.to_string(),
                    )],
                );
            }
        };

    let catalog = if !direct_nested_ids.is_empty() {
        let (cat, _) = if prefab_dir.exists() {
            PrefabCatalog::load_partial(config)
        } else {
            (PrefabCatalog::default(), Vec::new())
        };

        let mut deps = cat.raw_deps.clone();
        deps.insert(target_prefab_id.clone(), direct_nested_ids);
        if let Some(cycle) = find_cycle_reachable_from(&target_prefab_id, &deps) {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "promote",
                json!({}),
                vec![Diagnostic::error(
                    "PREFAB_CYCLE",
                    opts.instance.clone(),
                    format!("prefab dependency cycle detected: {}", cycle.join(" -> ")),
                )],
            );
        }

        let mut missing_diags = Vec::new();
        let mut dirty_diags = Vec::new();
        if let Err(err) = check_nested_prefabs_for_promote(
            &dom,
            target_ref,
            target_ref,
            &opts.input,
            &target_prefab_id,
            &cat,
            config,
            &mut missing_diags,
            &mut dirty_diags,
        ) {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "promote",
                json!({}),
                vec![Diagnostic::error(
                    "PROMOTE_NESTED_CHECK_ERROR",
                    opts.instance.clone(),
                    err.to_string(),
                )],
            );
        }
        if !missing_diags.is_empty() {
            return CommandOutcome::failure(EXIT_FAILURE, "promote", json!({}), missing_diags);
        }
        if !dirty_diags.is_empty() {
            return CommandOutcome::failure(
                EXIT_DIRTY_CHILD,
                "promote",
                json!({ "dirty_prefabs": dirty_diags.len() }),
                dirty_diags,
            );
        }
        Some(cat)
    } else {
        None
    };

    let current_pivot = resolve_model_pivot(&dom, target_ref);

    let mut extracted_dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut root_builder =
        InstanceBuilder::new(target_inst.class).with_name(target_inst.name.clone());
    for (&prop_name, prop_val) in &target_inst.properties {
        if prop_name.as_str() == "UniqueId" {
            continue;
        }
        root_builder.add_property(prop_name, prop_val.clone());
    }
    let extracted_root_ref = extracted_dom.insert(extracted_dom.root_ref(), root_builder);

    let ref_map = match clone_children_into(
        &dom,
        target_ref,
        &mut extracted_dom,
        extracted_root_ref,
        true,
        true,
    ) {
        Ok(map) => map,
        Err(err) => {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "promote",
                json!({}),
                vec![Diagnostic::error(
                    "EXTERNAL_REF_ERROR",
                    opts.instance.clone(),
                    err.to_string(),
                )],
            );
        }
    };

    let extracted_root_path = extracted_dom.full_path_of(extracted_root_ref, "/");
    if let Some(root_mut) = extracted_dom.get_by_ref_mut(extracted_root_ref)
        && let Err(err) = remap_instance_refs(root_mut, &extracted_root_path, &ref_map, true)
    {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "promote",
            json!({}),
            vec![Diagnostic::error(
                "EXTERNAL_REF_ERROR",
                opts.instance.clone(),
                err.to_string(),
            )],
        );
    }

    if let Err(err) =
        normalize_to_canonical_origin(&mut extracted_dom, extracted_root_ref, current_pivot)
    {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "promote",
            json!({}),
            vec![Diagnostic::error(
                "NORMALIZE_ERROR",
                opts.instance.clone(),
                err.to_string(),
            )],
        );
    }

    if let Some(cat) = &catalog
        && let Err(err) = collapse_nested_placements_for_promote(
            &mut extracted_dom,
            extracted_root_ref,
            extracted_root_ref,
            cat,
            config,
        )
    {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "promote",
            json!({}),
            vec![Diagnostic::error(
                "COLLAPSE_NESTED_ERROR",
                opts.instance.clone(),
                err.to_string(),
            )],
        );
    }

    let existing_canonical = if output_path.exists() && !opts.keep_root_overrides {
        match read_binary_file(&output_path) {
            Ok(existing) if existing.root().children().len() == 1 => {
                let r = existing.root().children()[0];
                existing.get_by_ref(r).map(|inst| {
                    (
                        inst.name.clone(),
                        get_attributes(inst).cloned(),
                        get_tags(inst).cloned(),
                        inst.properties.get(&ustr("LevelOfDetail")).cloned(),
                    )
                })
            }
            Ok(_) => None,
            Err(err) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "promote",
                    json!({}),
                    vec![Diagnostic::error(
                        "EXISTING_PREFAB_READ_ERROR",
                        output_path.display().to_string(),
                        err.to_string(),
                    )],
                );
            }
        }
    } else {
        None
    };

    if let Some(root_inst) = extracted_dom.get_by_ref_mut(extracted_root_ref) {
        if let Some((canon_name, canon_attrs, canon_tags, canon_lod)) = existing_canonical {
            root_inst.name = canon_name;
            if let Some(attrs) = canon_attrs {
                root_inst
                    .properties
                    .insert(ustr("Attributes"), Variant::Attributes(attrs));
            } else {
                root_inst.properties.remove(&ustr("Attributes"));
            }
            if let Some(tags) = canon_tags {
                root_inst
                    .properties
                    .insert(ustr("Tags"), Variant::Tags(sorted_dedup_tags(&tags)));
            } else {
                root_inst.properties.remove(&ustr("Tags"));
            }
            if let Some(lod) = canon_lod {
                root_inst.properties.insert(ustr("LevelOfDetail"), lod);
            } else {
                root_inst.properties.remove(&ustr("LevelOfDetail"));
            }
        } else if let Some(tags) = get_tags(root_inst).cloned() {
            root_inst
                .properties
                .insert(ustr("Tags"), Variant::Tags(sorted_dedup_tags(&tags)));
        }

        if let Some(Variant::Attributes(attrs)) = root_inst.properties.get_mut(&ustr("Attributes"))
        {
            attrs.remove(config.attribute_name.as_str());
            attrs.remove(TOTEM_CHILD_HASH_ATTR);
        }

        set_model_world_pivot(root_inst, CFrame::identity());
    }

    strip_unique_ids(&mut extracted_dom, extracted_root_ref);

    let final_diags = validate_dom_in_memory(&extracted_dom, config, true);
    if !final_diags.is_empty() {
        return CommandOutcome::failure(EXIT_FAILURE, "promote", json!({}), final_diags);
    }

    let (write_status, planned_bytes) = if opts.dry_run {
        match serialize_binary_to_bytes(&output_path, &extracted_dom, &[extracted_root_ref]) {
            Ok(bytes) => (None, Some(bytes.len())),
            Err(err) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "promote",
                    json!({}),
                    vec![Diagnostic::error(
                        "OUTPUT_SERIALIZE_ERROR",
                        output_path.display().to_string(),
                        err.to_string(),
                    )],
                );
            }
        }
    } else {
        match write_binary_file_atomic(&output_path, &extracted_dom, &[extracted_root_ref], true) {
            Ok(status) => (Some(status), None),
            Err(err) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "promote",
                    json!({}),
                    vec![Diagnostic::error(
                        "OUTPUT_WRITE_ERROR",
                        output_path.display().to_string(),
                        err.to_string(),
                    )],
                );
            }
        }
    };

    let mut summary = json!({
        "prefab_id": target_prefab_id,
        "output": output_path.display().to_string(),
        "kept_root_overrides": opts.keep_root_overrides,
        "dry_run": opts.dry_run,
    });
    if let Some(obj) = summary.as_object_mut() {
        if let Some(status) = write_status {
            obj.insert(
                "unchanged".to_string(),
                json!(status == WriteStatus::Unchanged),
            );
        }
        if let Some(bytes) = planned_bytes {
            obj.insert("planned_bytes".to_string(), json!(bytes));
        }
    }

    CommandOutcome::success("promote", summary, Vec::new())
}

fn normalize_to_canonical_origin(
    dom: &mut WeakDom,
    root_ref: Ref,
    current_pivot: CFrame,
) -> Result<(), TotemError> {
    let inv_pivot = inverse_cframe(current_pivot);

    let children: Vec<Ref> = dom
        .get_by_ref(root_ref)
        .map(|i| i.children().to_vec())
        .unwrap_or_default();

    for child in children {
        normalize_node_recursive(dom, child, inv_pivot)?;
    }
    Ok(())
}

fn normalize_node_recursive(
    dom: &mut WeakDom,
    node_ref: Ref,
    inv_pivot: CFrame,
) -> Result<(), TotemError> {
    let children = {
        let inst = dom
            .get_by_ref_mut(node_ref)
            .ok_or_else(|| TotemError::NotFound("missing node during normalize".into()))?;
        let class_name = inst.class.as_str();

        if is_base_part(class_name) {
            if let Some(cf) = get_cframe(inst) {
                inst.properties
                    .insert(ustr("CFrame"), Variant::CFrame(mul_cframe(inv_pivot, cf)));
            }
        } else if class_name == "Model"
            && let Some(wp) = get_world_pivot_data(inst)
        {
            set_model_world_pivot(inst, mul_cframe(inv_pivot, wp));
        }

        inst.children().to_vec()
    };

    for child in children {
        normalize_node_recursive(dom, child, inv_pivot)?;
    }
    Ok(())
}

fn collect_direct_nested_ids(
    dom: &WeakDom,
    node_ref: Ref,
    root_ref: Ref,
    attr_name: &str,
) -> Result<Vec<String>, TotemError> {
    let mut ids = BTreeSet::new();
    fn walk(
        dom: &WeakDom,
        node_ref: Ref,
        root_ref: Ref,
        attr_name: &str,
        ids: &mut BTreeSet<String>,
    ) -> Result<(), TotemError> {
        let inst = dom
            .get_by_ref(node_ref)
            .ok_or_else(|| TotemError::NotFound("missing instance during nested scan".into()))?;
        if node_ref != root_ref
            && let Some(id) = get_prefab_id_attr(inst, attr_name)?
        {
            ids.insert(id.to_string());
            return Ok(());
        }
        for &child in inst.children() {
            walk(dom, child, root_ref, attr_name, ids)?;
        }
        Ok(())
    }
    walk(dom, node_ref, root_ref, attr_name, &mut ids)?;
    Ok(ids.into_iter().collect())
}

#[allow(clippy::too_many_arguments)]
fn check_nested_prefabs_for_promote(
    dom: &WeakDom,
    node_ref: Ref,
    root_ref: Ref,
    input_path: &Path,
    parent_prefab_id: &str,
    catalog: &PrefabCatalog,
    config: &TotemConfig,
    missing_diags: &mut Vec<Diagnostic>,
    dirty_diags: &mut Vec<Diagnostic>,
) -> Result<(), TotemError> {
    let inst = dom.get_by_ref(node_ref).ok_or_else(|| {
        TotemError::NotFound("missing instance during nested promote check".into())
    })?;

    for &child in inst.children() {
        check_nested_prefabs_for_promote(
            dom,
            child,
            root_ref,
            input_path,
            parent_prefab_id,
            catalog,
            config,
            missing_diags,
            dirty_diags,
        )?;
    }

    if node_ref == root_ref {
        return Ok(());
    }

    let Some(nested_id) = get_prefab_id_attr(inst, &config.attribute_name)? else {
        return Ok(());
    };
    let inst_path = dom.full_path_of(node_ref, "/");

    let Some(canon) = catalog.prefabs.get(nested_id) else {
        missing_diags.push(Diagnostic::error(
            "MISSING_PREFAB",
            inst_path,
            format!(
                "nested prefab '{nested_id}' does not exist or failed to load; promote or fix '{nested_id}' before promoting '{parent_prefab_id}'"
            ),
        ));
        return Ok(());
    };

    let recomputed = compute_child_hash_with_attr(dom, node_ref, &config.attribute_name)?;
    let is_dirty = if let Some(attrs) = get_attributes(inst)
        && let Some(stamped_hash) = get_attr_string(attrs, TOTEM_CHILD_HASH_ATTR)?
    {
        recomputed != stamped_hash && recomputed != canon.child_hash
    } else if is_collapsed_pivot_stub(dom, node_ref) {
        false
    } else {
        recomputed != canon.child_hash
    };

    if is_dirty {
        let (eff_dom, eff_root) = canon.effective();
        let deltas = diff_model_against_canonical_with_attr(
            dom,
            node_ref,
            eff_dom,
            eff_root,
            &config.attribute_name,
        )?;
        let mut msg = format!(
            "nested prefab '{nested_id}' inside '{parent_prefab_id}' has unpromoted child modifications"
        );
        if !deltas.is_empty() {
            msg.push_str(&format!("\n  changes: {}", deltas.join("; ")));
        }
        msg.push_str(&format!(
            "\n  hint: promote the nested prefab first: `totem promote --input \"{}\" --instance \"{}\"`",
            input_path.display(),
            inst_path
        ));
        dirty_diags.push(Diagnostic::error("DIRTY_CHILD", inst_path, msg));
    }

    Ok(())
}

fn collapse_nested_placements_for_promote(
    dom: &mut WeakDom,
    node_ref: Ref,
    root_ref: Ref,
    catalog: &PrefabCatalog,
    config: &TotemConfig,
) -> Result<(), TotemError> {
    let nested_id = if node_ref != root_ref {
        let inst = dom.get_by_ref(node_ref).ok_or_else(|| {
            TotemError::NotFound("missing nested instance during collapse".into())
        })?;
        get_prefab_id_attr(inst, &config.attribute_name)?.map(str::to_owned)
    } else {
        None
    };

    if let Some(id) = nested_id {
        let pivot = resolve_model_pivot(dom, node_ref);
        clear_children(dom, node_ref);
        insert_totem_pivot_stub(dom, node_ref, pivot);

        if let Some(canon) = catalog.prefabs.get(&id) {
            strip_canonical_nested_defaults(dom, node_ref, &id, canon, config);
        } else if let Some(model) = dom.get_by_ref_mut(node_ref)
            && let Some(Variant::Attributes(attrs)) = model.properties.get_mut(&ustr("Attributes"))
        {
            attrs.remove(TOTEM_CHILD_HASH_ATTR);
        }
        return Ok(());
    }

    let children: Vec<Ref> = dom
        .get_by_ref(node_ref)
        .map(|i| i.children().to_vec())
        .unwrap_or_default();
    for child in children {
        collapse_nested_placements_for_promote(dom, child, root_ref, catalog, config)?;
    }
    Ok(())
}

fn strip_canonical_nested_defaults(
    dom: &mut WeakDom,
    nested_ref: Ref,
    nested_id: &str,
    canon: &CanonicalPrefab,
    config: &TotemConfig,
) {
    let Some(canon_root) = canon.dom.get_by_ref(canon.root_model_ref) else {
        return;
    };
    let canon_attrs = get_attributes(canon_root).cloned().unwrap_or_default();
    let canon_tags: BTreeSet<String> = get_tags(canon_root)
        .map(|t| t.iter().map(str::to_owned).collect())
        .unwrap_or_default();

    let Some(model) = dom.get_by_ref_mut(nested_ref) else {
        return;
    };

    let props_to_remove: Vec<_> = model
        .properties
        .iter()
        .filter_map(|(&prop_name, val)| {
            let key = prop_name.as_str();
            if matches!(key, "UniqueId" | "HistoryId" | "SourceAssetId") {
                return Some(prop_name);
            }
            if matches!(
                key,
                "Attributes" | "Tags" | "PrimaryPart" | "WorldPivotData" | "NeedsPivotMigration"
            ) {
                return None;
            }
            if let Some(canon_val) = canon_root.properties.get(&prop_name)
                && quantized_variant_eq(val, canon_val)
            {
                return Some(prop_name);
            }
            None
        })
        .collect();
    for prop in props_to_remove {
        model.properties.remove(&prop);
    }

    if let Some(Variant::Attributes(attrs)) = model.properties.get_mut(&ustr("Attributes")) {
        attrs.remove(TOTEM_CHILD_HASH_ATTR);
        let keys_to_remove: Vec<String> = attrs
            .iter()
            .filter_map(|(k, v)| {
                if k == &config.attribute_name {
                    return None;
                }
                if let Some(cv) = canon_attrs.get(k.as_str())
                    && quantized_variant_eq(v, cv)
                {
                    return Some(k.clone());
                }
                None
            })
            .collect();
        for k in keys_to_remove {
            attrs.remove(k.as_str());
        }
        attrs.insert(
            config.attribute_name.clone(),
            Variant::String(nested_id.to_string()),
        );
    }

    if let Some(tags) = get_tags(model).cloned() {
        let override_tags: Vec<String> = tags
            .iter()
            .filter(|t| !canon_tags.contains(*t))
            .map(str::to_owned)
            .collect();
        if override_tags.is_empty() {
            model.properties.remove(&ustr("Tags"));
        } else {
            let sorted = sorted_dedup_tags(&rbx_types::Tags::from(override_tags));
            model.properties.insert(ustr("Tags"), Variant::Tags(sorted));
        }
    }
}
