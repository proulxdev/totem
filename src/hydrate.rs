use std::collections::BTreeMap;
use std::path::PathBuf;

use rbx_dom_weak::{InstanceBuilder, WeakDom, ustr};
use rbx_types::{Attributes, CFrame, Ref, Variant};
use serde_json::json;

use crate::catalog::{
    CanonicalPrefab, MAX_NESTING_DEPTH, MAX_PREFAB_EXPANDED_INSTANCES, PrefabCatalog,
};
use crate::cframe::{inverse_cframe, mul_cframe};
use crate::config::TotemConfig;
use crate::diagnostics::{CommandOutcome, Diagnostic, EXIT_FAILURE};
use crate::dom::{
    ROJO_TARGET_PRIMARY_PART_ATTR, TOTEM_CHILD_HASH_ATTR, clear_children, clone_children_into,
    destroy_path_if_exists, get_attributes, get_cframe, get_prefab_id_attr, get_tags,
    get_world_pivot_data, is_base_part, read_binary_file, recreate_folder_at_path,
    remap_instance_refs, resolve_model_pivot, serialize_binary_to_bytes, set_model_world_pivot,
    sorted_dedup_tags, try_find_instance_by_path, write_binary_file_atomic,
};
use crate::error::TotemError;
use crate::hash::compute_child_hash_with_attr;
use crate::validate::{validate_catalog_banned_classes, validate_dom_in_memory};

const MAX_PLACE_EXPANDED_INSTANCES: usize = 2_000_000;

struct HydrateBudget {
    max_depth: usize,
    max_instances: usize,
    expanded_instances: usize,
}

impl HydrateBudget {
    fn new(max_depth: usize, max_instances: usize) -> Self {
        Self {
            max_depth,
            max_instances,
            expanded_instances: 0,
        }
    }

    fn check_depth(&self, depth: usize) -> Result<(), TotemError> {
        if depth > self.max_depth {
            return Err(TotemError::InvalidArgument(format!(
                "prefab nesting depth {depth} exceeds maximum limit of {}",
                self.max_depth
            )));
        }
        Ok(())
    }

    fn record_instances(&mut self, added: usize) -> Result<(), TotemError> {
        self.expanded_instances = self.expanded_instances.saturating_add(added);
        if self.expanded_instances > self.max_instances {
            return Err(TotemError::InvalidArgument(format!(
                "hydrated instance count ({}) exceeds safety limit of {}",
                self.expanded_instances, self.max_instances
            )));
        }
        Ok(())
    }
}
#[derive(Debug, Clone)]
pub struct HydrateOptions {
    pub input: PathBuf,
    pub output: PathBuf,
    pub release: bool,
    pub dry_run: bool,
}

pub fn hydrate(opts: &HydrateOptions, config: &TotemConfig) -> CommandOutcome {
    if let Err(err) = config.validate_ranges() {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "hydrate",
            json!({}),
            vec![Diagnostic::error(
                "CONFIG_ERROR",
                String::new(),
                err.to_string(),
            )],
        );
    }

    let mut dom = match read_binary_file(&opts.input) {
        Ok(dom) => dom,
        Err(err) => {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "hydrate",
                json!({}),
                vec![Diagnostic::error(
                    "INPUT_READ_ERROR",
                    opts.input.display().to_string(),
                    err.to_string(),
                )],
            );
        }
    };

    let catalog = match PrefabCatalog::load(config) {
        Ok(cat) => cat,
        Err(diags) => {
            return CommandOutcome::failure(EXIT_FAILURE, "hydrate", json!({}), diags);
        }
    };

    let catalog_banned_diags = validate_catalog_banned_classes(&catalog, config);
    if !catalog_banned_diags.is_empty() {
        return CommandOutcome::failure(EXIT_FAILURE, "hydrate", json!({}), catalog_banned_diags);
    }

    if opts.release {
        destroy_path_if_exists(&mut dom, &config.palette.target_path);
    }

    let mut hydrated_count = 0usize;
    let mut place_budget = HydrateBudget::new(MAX_NESTING_DEPTH, MAX_PLACE_EXPANDED_INSTANCES);
    for search_root in &config.search_roots {
        if let Some(root_ref) = try_find_instance_by_path(&dom, search_root)
            && let Err(err) = walk_and_hydrate(
                &mut dom,
                root_ref,
                &catalog.prefabs,
                config,
                opts.release,
                0,
                &mut place_budget,
                &mut hydrated_count,
            )
        {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "hydrate",
                json!({ "hydrated": hydrated_count }),
                vec![Diagnostic::error(
                    "HYDRATE_ERROR",
                    search_root,
                    err.to_string(),
                )],
            );
        }
    }

    if hydrated_count > 0
        && let Some(ws_ref) = try_find_instance_by_path(&dom, "Workspace")
        && let Some(ws) = dom.get_by_ref_mut(ws_ref)
    {
        // Prevent Roblox Studio from running legacy place-wide pivot migration on Rojo/synthetic places.
        ws.properties
            .entry(ustr("NeedsPivotMigration"))
            .or_insert(Variant::Bool(false));
    }

    let mut palette_count = 0usize;
    if config.palette.enabled && !opts.release {
        match populate_palette(&mut dom, &catalog, config) {
            Ok(count) => palette_count = count,
            Err(err) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "hydrate",
                    json!({ "hydrated": hydrated_count }),
                    vec![Diagnostic::error(
                        "PALETTE_ERROR",
                        config.palette.target_path.clone(),
                        err.to_string(),
                    )],
                );
            }
        }
    }

    let validation_diags = validate_dom_in_memory(&dom, config, false);
    if !validation_diags.is_empty() {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "hydrate",
            json!({
                "hydrated": hydrated_count,
                "palette_entries": palette_count,
            }),
            validation_diags,
        );
    }

    let serialized_bytes = if opts.dry_run {
        match serialize_binary_to_bytes(&opts.output, &dom, dom.root().children()) {
            Ok(bytes) => Some(bytes.len()),
            Err(err) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "hydrate",
                    json!({}),
                    vec![Diagnostic::error(
                        "OUTPUT_SERIALIZE_ERROR",
                        opts.output.display().to_string(),
                        err.to_string(),
                    )],
                );
            }
        }
    } else {
        if let Err(err) = write_binary_file_atomic(&opts.output, &dom, dom.root().children(), false)
        {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "hydrate",
                json!({}),
                vec![Diagnostic::error(
                    "OUTPUT_WRITE_ERROR",
                    opts.output.display().to_string(),
                    err.to_string(),
                )],
            );
        }
        None
    };

    let mut summary = json!({
        "hydrated": hydrated_count,
        "palette_entries": palette_count,
        "release": opts.release,
        "dry_run": opts.dry_run,
    });
    if let (Some(bytes), Some(obj)) = (serialized_bytes, summary.as_object_mut()) {
        obj.insert(
            "would_write".to_string(),
            json!(opts.output.display().to_string()),
        );
        obj.insert("planned_bytes".to_string(), json!(bytes));
    }

    CommandOutcome::success("hydrate", summary, Vec::new())
}

pub(crate) fn hydrate_nested_children_for_catalog(
    dom: &mut WeakDom,
    root_model_ref: Ref,
    prefabs: &BTreeMap<String, CanonicalPrefab>,
    config: &TotemConfig,
) -> Result<(), TotemError> {
    let children: Vec<Ref> = dom
        .get_by_ref(root_model_ref)
        .map(|i| i.children().to_vec())
        .unwrap_or_default();
    let mut dummy = 0usize;
    let mut budget = HydrateBudget::new(MAX_NESTING_DEPTH, MAX_PREFAB_EXPANDED_INSTANCES);
    for child in children {
        walk_and_hydrate(
            dom,
            child,
            prefabs,
            config,
            true,
            1,
            &mut budget,
            &mut dummy,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn walk_and_hydrate(
    dom: &mut WeakDom,
    node_ref: Ref,
    prefabs: &BTreeMap<String, CanonicalPrefab>,
    config: &TotemConfig,
    release: bool,
    depth: usize,
    budget: &mut HydrateBudget,
    hydrated_count: &mut usize,
) -> Result<(), TotemError> {
    let prefab_id = {
        let inst = dom
            .get_by_ref(node_ref)
            .ok_or_else(|| TotemError::NotFound("missing instance during hydrate walk".into()))?;
        get_prefab_id_attr(inst, &config.attribute_name)?.map(str::to_owned)
    };

    if let Some(id) = prefab_id {
        hydrate_marker(
            dom,
            node_ref,
            &id,
            prefabs,
            config,
            release,
            depth,
            budget,
            hydrated_count,
        )?;
        return Ok(());
    }

    let children: Vec<Ref> = dom
        .get_by_ref(node_ref)
        .map(|i| i.children().to_vec())
        .unwrap_or_default();
    for child in children {
        walk_and_hydrate(
            dom,
            child,
            prefabs,
            config,
            release,
            depth,
            budget,
            hydrated_count,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn hydrate_marker(
    dom: &mut WeakDom,
    marker_ref: Ref,
    prefab_id: &str,
    prefabs: &BTreeMap<String, CanonicalPrefab>,
    config: &TotemConfig,
    release: bool,
    depth: usize,
    budget: &mut HydrateBudget,
    hydrated_count: &mut usize,
) -> Result<(), TotemError> {
    budget.check_depth(depth)?;
    let canonical = prefabs
        .get(prefab_id)
        .ok_or_else(|| TotemError::NotFound(format!("missing canonical prefab '{prefab_id}'")))?;

    let target_pivot = resolve_model_pivot(dom, marker_ref);
    let (eff_dom, eff_root) = canonical.effective();
    let source_pivot = resolve_model_pivot(eff_dom, eff_root);

    let (marker_attrs, marker_tags) = {
        let marker = dom
            .get_by_ref(marker_ref)
            .ok_or_else(|| TotemError::NotFound("missing marker instance during hydrate".into()))?;
        (
            get_attributes(marker).cloned().unwrap_or_default(),
            get_tags(marker).cloned(),
        )
    };

    clear_children(dom, marker_ref);

    let ref_map = clone_children_into(
        &canonical.dom,
        canonical.root_model_ref,
        dom,
        marker_ref,
        true,
        false,
    )?;
    budget.record_instances(ref_map.len())?;

    let canonical_root = canonical
        .dom
        .get_by_ref(canonical.root_model_ref)
        .ok_or_else(|| TotemError::NotFound("canonical root missing".into()))?;
    let canonical_attrs = get_attributes(canonical_root).cloned().unwrap_or_default();
    let canonical_tags = get_tags(canonical_root).cloned();
    let canonical_world_pivot = get_world_pivot_data(canonical_root);
    let canonical_has_primary_part = matches!(
        canonical_root.properties.get(&ustr("PrimaryPart")),
        Some(Variant::Ref(r)) if r.is_some()
    );

    let marker_path = dom.full_path_of(marker_ref, "/");
    {
        let marker = dom
            .get_by_ref_mut(marker_ref)
            .ok_or_else(|| TotemError::NotFound("marker disappeared during hydrate".into()))?;
        marker.properties.remove(&ustr("PrimaryPart"));
        marker.properties.remove(&ustr("WorldPivotData"));
        marker.properties.remove(&ustr("NeedsPivotMigration"));
        for (&prop_name, prop_val) in &canonical_root.properties {
            let name_str = prop_name.as_str();
            if matches!(name_str, "Attributes" | "Tags" | "UniqueId" | "HistoryId") {
                continue;
            }
            marker.properties.insert(prop_name, prop_val.clone());
        }
        remap_instance_refs(marker, &marker_path, &ref_map, false)?;

        let mut merged_attrs = Attributes::new();
        for (k, v) in canonical_attrs {
            if k != TOTEM_CHILD_HASH_ATTR {
                merged_attrs.insert(k, v);
            }
        }
        for (k, v) in marker_attrs {
            if k != TOTEM_CHILD_HASH_ATTR {
                merged_attrs.insert(k, v);
            }
        }
        merged_attrs.insert(
            config.attribute_name.clone(),
            Variant::String(prefab_id.to_string()),
        );
        marker
            .properties
            .insert(ustr("Attributes"), Variant::Attributes(merged_attrs));

        if canonical_tags.is_some() || marker_tags.is_some() {
            let mut combined = canonical_tags.unwrap_or_default();
            if let Some(m_tags) = marker_tags {
                for t in m_tags.iter() {
                    combined.push(t);
                }
            }
            let sorted = sorted_dedup_tags(&combined);
            marker
                .properties
                .insert(ustr("Tags"), Variant::Tags(sorted));
        }
    }

    let delta = mul_cframe(target_pivot, inverse_cframe(source_pivot));

    if let Some(wp) = canonical_world_pivot {
        let new_wp = mul_cframe(delta, wp);
        if let Some(marker) = dom.get_by_ref_mut(marker_ref) {
            set_model_world_pivot(marker, new_wp);
        }
    } else if !canonical_has_primary_part && let Some(marker) = dom.get_by_ref_mut(marker_ref) {
        set_model_world_pivot(marker, target_pivot);
    }

    let root_children: Vec<Ref> = dom
        .get_by_ref(marker_ref)
        .map(|m| m.children().to_vec())
        .unwrap_or_default();
    for &child_ref in &root_children {
        transform_subtree(dom, child_ref, delta)?;
    }
    for child_ref in root_children {
        walk_and_hydrate(
            dom,
            child_ref,
            prefabs,
            config,
            release,
            depth + 1,
            budget,
            hydrated_count,
        )?;
    }

    if release {
        if let Some(marker) = dom.get_by_ref_mut(marker_ref)
            && let Some(Variant::Attributes(attrs)) = marker.properties.get_mut(&ustr("Attributes"))
        {
            attrs.remove(TOTEM_CHILD_HASH_ATTR);
            attrs.remove(ROJO_TARGET_PRIMARY_PART_ATTR);
        }
    } else {
        let child_hash = compute_child_hash_with_attr(dom, marker_ref, &config.attribute_name)?;
        if let Some(marker) = dom.get_by_ref_mut(marker_ref)
            && let Some(Variant::Attributes(attrs)) = marker.properties.get_mut(&ustr("Attributes"))
        {
            attrs.insert(
                TOTEM_CHILD_HASH_ATTR.to_string(),
                Variant::String(child_hash),
            );
        }
    }

    *hydrated_count += 1;
    Ok(())
}

fn transform_subtree(dom: &mut WeakDom, node_ref: Ref, delta: CFrame) -> Result<(), TotemError> {
    let children: Vec<Ref> = {
        let inst = dom
            .get_by_ref_mut(node_ref)
            .ok_or_else(|| TotemError::NotFound("missing node during transform".into()))?;
        let class_name = inst.class.as_str();
        if is_base_part(class_name) {
            if let Some(cf) = get_cframe(inst) {
                inst.properties
                    .insert(ustr("CFrame"), Variant::CFrame(mul_cframe(delta, cf)));
            }
        } else if class_name == "Model"
            && let Some(wp) = get_world_pivot_data(inst)
        {
            set_model_world_pivot(inst, mul_cframe(delta, wp));
        }

        inst.children().to_vec()
    };

    for child_ref in children {
        transform_subtree(dom, child_ref, delta)?;
    }
    Ok(())
}

fn populate_palette(
    dom: &mut WeakDom,
    catalog: &PrefabCatalog,
    config: &TotemConfig,
) -> Result<usize, TotemError> {
    let palette_folder = recreate_folder_at_path(dom, &config.palette.target_path)?;
    let mut count = 0usize;
    let mut dummy_hydrated = 0usize;

    let mut palette_budget = HydrateBudget::new(MAX_NESTING_DEPTH, MAX_PLACE_EXPANDED_INSTANCES);
    for (id, canonical) in &catalog.prefabs {
        let (eff_dom, eff_root) = canonical.effective();
        let source_pivot = resolve_model_pivot(eff_dom, eff_root);
        let mut attrs = Attributes::new();
        attrs.insert(config.attribute_name.clone(), Variant::String(id.clone()));
        let marker = InstanceBuilder::new("Model")
            .with_name(id.clone())
            .with_property("Attributes", attrs)
            .with_property(
                "WorldPivotData",
                Variant::OptionalCFrame(Some(source_pivot)),
            );
        let marker_ref = dom.insert(palette_folder, marker);

        hydrate_marker(
            dom,
            marker_ref,
            id,
            &catalog.prefabs,
            config,
            false,
            0,
            &mut palette_budget,
            &mut dummy_hydrated,
        )?;
        count += 1;
    }

    Ok(count)
}
