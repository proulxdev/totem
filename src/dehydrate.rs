use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rbx_dom_weak::{WeakDom, ustr};
use rbx_types::{Ref, Variant};
use serde_json::json;

use crate::catalog::PrefabCatalog;
use crate::config::TotemConfig;
use crate::diagnostics::{CommandOutcome, Diagnostic, EXIT_DIRTY_CHILD, EXIT_FAILURE};
use crate::dom::{
    ROJO_ID_ATTR, ROJO_TARGET_PRIMARY_PART_ATTR, TOTEM_CHILD_HASH_ATTR, clear_children,
    destroy_path_if_exists, get_attr_string, get_attributes, get_attributes_mut,
    get_prefab_id_attr, get_raw_string_attr, insert_totem_pivot_stub, is_collapsed_pivot_stub,
    read_binary_file, resolve_model_pivot, serialize_binary_to_bytes, try_find_instance_by_path,
    write_binary_file_atomic,
};
use crate::error::TotemError;
use crate::hash::{
    compute_child_hash_with_attr, diff_model_against_canonical_with_attr,
    strip_canonical_model_defaults,
};

#[derive(Debug, Clone)]
pub struct DehydrateOptions {
    pub input: PathBuf,
    pub output: PathBuf,
    pub force: bool,
    pub dry_run: bool,
}

pub fn dehydrate(opts: &DehydrateOptions, config: &TotemConfig) -> CommandOutcome {
    if let Err(err) = config.validate_ranges() {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "dehydrate",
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
                "dehydrate",
                json!({}),
                vec![Diagnostic::error(
                    "INPUT_READ_ERROR",
                    opts.input.display().to_string(),
                    err.to_string(),
                )],
            );
        }
    };

    let catalog = if config.resolved_prefab_dir().exists() {
        let (cat, load_diags) = PrefabCatalog::load_partial(config);
        if !load_diags.is_empty() && cat.prefabs.is_empty() {
            return CommandOutcome::failure(EXIT_FAILURE, "dehydrate", json!({}), load_diags);
        }
        cat
    } else {
        PrefabCatalog::default()
    };

    destroy_path_if_exists(&mut dom, &config.palette.target_path);

    let mut dirty_diagnostics: Vec<Diagnostic> = Vec::new();
    let mut checked_refs: HashSet<Ref> = HashSet::new();
    for search_root in &config.search_roots {
        if let Some(root_ref) = try_find_instance_by_path(&dom, search_root)
            && let Err(err) = check_dirty_children_recursive(
                &dom,
                root_ref,
                &opts.input,
                &catalog,
                config,
                &mut checked_refs,
                &mut dirty_diagnostics,
            )
        {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "dehydrate",
                json!({}),
                vec![Diagnostic::error(
                    "DEHYDRATE_CHECK_ERROR",
                    search_root,
                    err.to_string(),
                )],
            );
        }
    }

    if !dirty_diagnostics.is_empty() && !opts.force {
        return CommandOutcome::failure(
            EXIT_DIRTY_CHILD,
            "dehydrate",
            json!({
                "dirty_prefabs": dirty_diagnostics.len(),
                "dehydrated": 0,
                "dry_run": opts.dry_run,
            }),
            dirty_diagnostics,
        );
    }

    let mut used_rojo_ids = match collect_surviving_rojo_ids(&dom, config) {
        Ok(ids) => ids,
        Err(err) => {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "dehydrate",
                json!({}),
                vec![Diagnostic::error(
                    "DEHYDRATE_COLLAPSE_ERROR",
                    String::new(),
                    err.to_string(),
                )],
            );
        }
    };

    let mut collapsed_refs: HashSet<Ref> = HashSet::new();
    let mut collapsed_count = 0usize;
    for search_root in &config.search_roots {
        if let Some(root_ref) = try_find_instance_by_path(&dom, search_root)
            && let Err(err) = collapse_outermost_placements(
                &mut dom,
                root_ref,
                &catalog,
                config,
                &mut used_rojo_ids,
                &mut collapsed_refs,
                &mut collapsed_count,
            )
        {
            return CommandOutcome::failure(
                EXIT_FAILURE,
                "dehydrate",
                json!({ "dehydrated": collapsed_count }),
                vec![Diagnostic::error(
                    "DEHYDRATE_COLLAPSE_ERROR",
                    search_root,
                    err.to_string(),
                )],
            );
        }
    }

    let serialized_bytes = if opts.dry_run {
        match serialize_binary_to_bytes(&opts.output, &dom, dom.root().children()) {
            Ok(bytes) => Some(bytes.len()),
            Err(err) => {
                return CommandOutcome::failure(
                    EXIT_FAILURE,
                    "dehydrate",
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
                "dehydrate",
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

    let warnings: Vec<Diagnostic> = dirty_diagnostics
        .into_iter()
        .map(|d| Diagnostic::warning(d.code, d.instance_path, d.message))
        .collect();

    let mut summary = json!({
        "dehydrated": collapsed_count,
        "forced": opts.force,
        "dirty_overridden": warnings.len(),
        "dry_run": opts.dry_run,
    });
    if let (Some(bytes), Some(obj)) = (serialized_bytes, summary.as_object_mut()) {
        obj.insert(
            "would_write".to_string(),
            json!(opts.output.display().to_string()),
        );
        obj.insert("planned_bytes".to_string(), json!(bytes));
    }

    CommandOutcome::success("dehydrate", summary, warnings)
}

fn check_dirty_children_recursive(
    dom: &WeakDom,
    node_ref: Ref,
    input_path: &Path,
    catalog: &PrefabCatalog,
    config: &TotemConfig,
    checked_refs: &mut HashSet<Ref>,
    dirty_diagnostics: &mut Vec<Diagnostic>,
) -> Result<(), TotemError> {
    if !checked_refs.insert(node_ref) {
        return Ok(());
    }

    let inst = dom
        .get_by_ref(node_ref)
        .ok_or_else(|| TotemError::NotFound("missing instance during dirty check".into()))?;

    if let Some(prefab_id) = get_prefab_id_attr(inst, &config.attribute_name)? {
        let stamped_hash = match get_attributes(inst) {
            Some(attrs) => get_attr_string(attrs, TOTEM_CHILD_HASH_ATTR)?,
            None => None,
        };
        let canonical = catalog.prefabs.get(prefab_id);

        let dirty_reason = if let Some(stamped) = stamped_hash {
            let recomputed = compute_child_hash_with_attr(dom, node_ref, &config.attribute_name)?;
            let matches_stamped = recomputed == stamped;
            let matches_canonical = canonical.is_some_and(|c| c.child_hash == recomputed);
            if !matches_stamped && !matches_canonical {
                Some(format!(
                    "placed prefab '{prefab_id}' has unpromoted child modifications (stamped {stamped}, recomputed {recomputed})"
                ))
            } else {
                None
            }
        } else if !is_collapsed_pivot_stub(dom, node_ref)
            && let Some(canon) = canonical
        {
            let recomputed = compute_child_hash_with_attr(dom, node_ref, &config.attribute_name)?;
            if recomputed != canon.child_hash {
                Some(format!(
                    "placed prefab '{prefab_id}' has unpromoted child modifications (canonical {}, recomputed {recomputed})",
                    canon.child_hash
                ))
            } else {
                None
            }
        } else {
            None
        };

        if let Some(mut msg) = dirty_reason {
            let inst_path = dom.full_path_of(node_ref, "/");
            if let Some(canon) = canonical {
                let (eff_dom, eff_root) = canon.effective();
                let deltas = diff_model_against_canonical_with_attr(
                    dom,
                    node_ref,
                    eff_dom,
                    eff_root,
                    &config.attribute_name,
                )?;
                if !deltas.is_empty() {
                    msg.push_str(&format!("\n  changes: {}", deltas.join("; ")));
                }
            }
            msg.push_str(&format!(
                "\n  hint: run `totem promote --input \"{}\" --instance \"{}\"` to save edits, or re-run with `--force` to discard.",
                input_path.display(),
                inst_path
            ));
            dirty_diagnostics.push(Diagnostic::error("DIRTY_CHILD", inst_path, msg));
        }
    }

    for &child_ref in inst.children() {
        check_dirty_children_recursive(
            dom,
            child_ref,
            input_path,
            catalog,
            config,
            checked_refs,
            dirty_diagnostics,
        )?;
    }
    Ok(())
}

fn collect_surviving_rojo_ids(
    dom: &WeakDom,
    config: &TotemConfig,
) -> Result<HashSet<String>, TotemError> {
    let search_root_refs: HashSet<Ref> = config
        .search_roots
        .iter()
        .filter_map(|sr| try_find_instance_by_path(dom, sr))
        .collect();
    let mut used_ids = HashSet::new();

    fn walk(
        dom: &WeakDom,
        node_ref: Ref,
        in_search_root: bool,
        search_root_refs: &HashSet<Ref>,
        config: &TotemConfig,
        used_ids: &mut HashSet<String>,
    ) -> Result<(), TotemError> {
        let Some(inst) = dom.get_by_ref(node_ref) else {
            return Ok(());
        };
        if let Some(id) = get_raw_string_attr(inst, ROJO_ID_ATTR) {
            used_ids.insert(id.to_string());
        }
        let here_in_search_root = in_search_root || search_root_refs.contains(&node_ref);
        if here_in_search_root && get_prefab_id_attr(inst, &config.attribute_name)?.is_some() {
            return Ok(());
        }
        for &child_ref in inst.children() {
            walk(
                dom,
                child_ref,
                here_in_search_root,
                search_root_refs,
                config,
                used_ids,
            )?;
        }
        Ok(())
    }

    walk(
        dom,
        dom.root_ref(),
        false,
        &search_root_refs,
        config,
        &mut used_ids,
    )?;
    Ok(used_ids)
}

fn collapse_outermost_placements(
    dom: &mut WeakDom,
    node_ref: Ref,
    catalog: &PrefabCatalog,
    config: &TotemConfig,
    used_rojo_ids: &mut HashSet<String>,
    collapsed_refs: &mut HashSet<Ref>,
    collapsed_count: &mut usize,
) -> Result<(), TotemError> {
    if collapsed_refs.contains(&node_ref) {
        return Ok(());
    }

    let (prefab_id_opt, prev_rojo_primary_id) = {
        let inst = dom
            .get_by_ref(node_ref)
            .ok_or_else(|| TotemError::NotFound("missing instance during dehydrate".into()))?;
        (
            get_prefab_id_attr(inst, &config.attribute_name)?.map(str::to_owned),
            get_raw_string_attr(inst, ROJO_TARGET_PRIMARY_PART_ATTR).map(str::to_owned),
        )
    };

    if let Some(prefab_id) = prefab_id_opt {
        collapsed_refs.insert(node_ref);
        let current_pivot = resolve_model_pivot(dom, node_ref);
        clear_children(dom, node_ref);
        let pivot_ref = insert_totem_pivot_stub(dom, node_ref, current_pivot);

        if let Some(id) = prev_rojo_primary_id {
            if !id.is_empty() && used_rojo_ids.insert(id.clone()) {
                if let Some(pivot_inst) = dom.get_by_ref_mut(pivot_ref) {
                    get_attributes_mut(pivot_inst)
                        .insert(ROJO_ID_ATTR.to_string(), Variant::String(id));
                }
            } else if let Some(model) = dom.get_by_ref_mut(node_ref)
                && let Some(Variant::Attributes(attrs)) =
                    model.properties.get_mut(&ustr("Attributes"))
            {
                attrs.remove(ROJO_TARGET_PRIMARY_PART_ATTR);
            }
        }

        let canon_root = catalog
            .prefabs
            .get(&prefab_id)
            .and_then(|c| c.dom.get_by_ref(c.root_model_ref));
        strip_canonical_model_defaults(
            dom,
            node_ref,
            &prefab_id,
            canon_root,
            &config.attribute_name,
            false,
        );

        *collapsed_count += 1;
        return Ok(());
    }

    let children: Vec<Ref> = dom
        .get_by_ref(node_ref)
        .map(|i| i.children().to_vec())
        .unwrap_or_default();
    for child_ref in children {
        collapse_outermost_placements(
            dom,
            child_ref,
            catalog,
            config,
            used_rojo_ids,
            collapsed_refs,
            collapsed_count,
        )?;
    }
    Ok(())
}
