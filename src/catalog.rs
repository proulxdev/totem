use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use rbx_dom_weak::WeakDom;
use rbx_types::Ref;
use walkdir::WalkDir;

use crate::config::TotemConfig;
use crate::diagnostics::Diagnostic;
use crate::dom::{
    clone_model_dom, find_cross_boundary_nested_refs, get_prefab_id_attr, read_binary_file,
    validate_prefab_id,
};
use crate::error::TotemError;
use crate::hash::compute_child_hash_with_attr;
use crate::hydrate::hydrate_nested_children_for_catalog;

pub const MAX_NESTING_DEPTH: usize = 32;
pub const MAX_PREFAB_EXPANDED_INSTANCES: usize = 500_000;

#[derive(Debug)]
pub struct CanonicalPrefab {
    pub id: String,
    pub path: PathBuf,
    pub dom: WeakDom,
    pub root_model_ref: Ref,
    pub effective_dom: Option<(WeakDom, Ref)>,
    pub nested_deps: Vec<String>,
    pub child_hash: String,
}

impl CanonicalPrefab {
    /// Returns the expanded canonical DOM (with nested prefabs hydrated) when this prefab
    /// has nested dependencies, or the raw DOM otherwise.
    pub fn effective(&self) -> (&WeakDom, Ref) {
        match &self.effective_dom {
            Some((dom, root)) => (dom, *root),
            None => (&self.dom, self.root_model_ref),
        }
    }
}

#[derive(Debug, Default)]
pub struct PrefabCatalog {
    pub prefabs: BTreeMap<String, CanonicalPrefab>,
    pub raw_deps: BTreeMap<String, Vec<String>>,
}

struct LoadedRawPrefab {
    id: String,
    path: PathBuf,
    dom: WeakDom,
    root_model_ref: Ref,
    nested_refs: Vec<(String, String)>,
    own_node_count: usize,
    direct_nested_occurrences: Vec<String>,
}

enum PrefabLoadItem {
    Ok(LoadedRawPrefab),
    Err(Diagnostic),
}

impl PrefabCatalog {
    /// Load every `.rbxm` file in `config.resolved_prefab_dir()` in parallel.
    pub fn load(config: &TotemConfig) -> Result<Self, Vec<Diagnostic>> {
        let (catalog, diagnostics) = Self::load_partial(config);
        if diagnostics.is_empty() {
            Ok(catalog)
        } else {
            Err(diagnostics)
        }
    }

    /// Load all valid `.rbxm` files in `config.resolved_prefab_dir()` in parallel while collecting per-file errors.
    pub fn load_partial(config: &TotemConfig) -> (Self, Vec<Diagnostic>) {
        let prefab_dir = config.resolved_prefab_dir();
        if !prefab_dir.exists() {
            return (
                Self::default(),
                vec![Diagnostic::error(
                    "PREFAB_DIR_NOT_FOUND",
                    prefab_dir.display().to_string(),
                    format!("prefab directory does not exist: {}", prefab_dir.display()),
                )],
            );
        }
        if !prefab_dir.is_dir() {
            return (
                Self::default(),
                vec![Diagnostic::error(
                    "PREFAB_DIR_INVALID",
                    prefab_dir.display().to_string(),
                    format!("prefab_dir is not a directory: {}", prefab_dir.display()),
                )],
            );
        }

        let mut file_paths: Vec<PathBuf> = Vec::new();
        let mut walk_diagnostics = Vec::new();

        for entry in WalkDir::new(&prefab_dir).sort_by_file_name() {
            match entry {
                Ok(entry) if entry.file_type().is_file() => {
                    if entry.path().extension().and_then(|e| e.to_str()) == Some("rbxm") {
                        file_paths.push(entry.into_path());
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    walk_diagnostics.push(Diagnostic::error(
                        "PREFAB_WALK_ERROR",
                        prefab_dir.display().to_string(),
                        format!("failed to traverse prefab directory: {err}"),
                    ));
                }
            }
        }
        file_paths.sort();

        let results: Vec<PrefabLoadItem> = file_paths
            .par_iter()
            .filter_map(|path| load_raw_prefab(path, &prefab_dir, config))
            .collect();

        let mut catalog = PrefabCatalog::default();
        let mut diagnostics = walk_diagnostics;
        let mut raw_prefabs: BTreeMap<String, LoadedRawPrefab> = BTreeMap::new();

        for item in results {
            match item {
                PrefabLoadItem::Ok(raw) => {
                    raw_prefabs.insert(raw.id.clone(), raw);
                }
                PrefabLoadItem::Err(diag) => {
                    diagnostics.push(diag);
                }
            }
        }

        let mut poisoned: HashSet<String> = HashSet::new();
        let mut deps: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for (id, raw) in &raw_prefabs {
            let mut unique_nested = BTreeSet::new();
            for (inst_path, nested_id) in &raw.nested_refs {
                unique_nested.insert(nested_id.clone());
                if !raw_prefabs.contains_key(nested_id) {
                    diagnostics.push(Diagnostic::error(
                        "MISSING_PREFAB",
                        format!("{}:{inst_path}", raw.path.display()),
                        format!("prefab '{id}' references missing nested prefab '{nested_id}'"),
                    ));
                    poisoned.insert(id.clone());
                }
            }
            deps.insert(id.clone(), unique_nested.into_iter().collect());
        }
        catalog.raw_deps = deps.clone();

        let mut state: HashMap<String, u8> = HashMap::new();
        let mut stack: Vec<String> = Vec::new();
        let mut topo_order: Vec<String> = Vec::new();
        let all_ids: Vec<String> = raw_prefabs.keys().cloned().collect();

        for id in &all_ids {
            if state.get(id).copied().unwrap_or(0) == 0 {
                dfs_prefab_deps(
                    id,
                    &deps,
                    &raw_prefabs,
                    &mut state,
                    &mut stack,
                    &mut poisoned,
                    &mut topo_order,
                    &mut diagnostics,
                );
            }
        }

        let mut depths: HashMap<String, usize> = HashMap::new();
        let mut expanded_counts: HashMap<String, usize> = HashMap::new();

        for id in topo_order {
            let Some(raw) = raw_prefabs.remove(&id) else {
                continue;
            };
            let nested_deps = deps.remove(&id).unwrap_or_default();
            if nested_deps.is_empty() {
                depths.insert(id.clone(), 0);
                expanded_counts.insert(id.clone(), raw.own_node_count);
                match compute_child_hash_with_attr(
                    &raw.dom,
                    raw.root_model_ref,
                    &config.attribute_name,
                ) {
                    Ok(child_hash) => {
                        catalog.prefabs.insert(
                            id.clone(),
                            CanonicalPrefab {
                                id,
                                path: raw.path,
                                dom: raw.dom,
                                root_model_ref: raw.root_model_ref,
                                effective_dom: None,
                                nested_deps,
                                child_hash,
                            },
                        );
                    }
                    Err(err) => {
                        diagnostics.push(Diagnostic::error(
                            "PREFAB_HASH_ERROR",
                            raw.path.display().to_string(),
                            format!("failed to compute child hash for prefab '{id}': {err}"),
                        ));
                    }
                }
            } else {
                let mut missing_or_blocked = false;
                let mut max_child_depth = 0usize;
                let mut total_instances = raw.own_node_count;

                for dep in &raw.direct_nested_occurrences {
                    let (Some(&dep_depth), Some(&dep_count)) =
                        (depths.get(dep), expanded_counts.get(dep))
                    else {
                        missing_or_blocked = true;
                        break;
                    };
                    max_child_depth = max_child_depth.max(dep_depth);
                    total_instances = total_instances.saturating_add(dep_count);
                }

                if missing_or_blocked {
                    continue;
                }

                let depth = max_child_depth + 1;
                if depth > MAX_NESTING_DEPTH {
                    diagnostics.push(Diagnostic::error(
                        "PREFAB_DEPTH_EXCEEDED",
                        raw.path.display().to_string(),
                        format!(
                            "prefab '{id}' exceeds maximum nesting depth of {MAX_NESTING_DEPTH} (depth {depth})"
                        ),
                    ));
                    continue;
                }
                if total_instances > MAX_PREFAB_EXPANDED_INSTANCES {
                    diagnostics.push(Diagnostic::error(
                        "PREFAB_EXPANSION_LIMIT",
                        raw.path.display().to_string(),
                        format!(
                            "prefab '{id}' expands to {total_instances} instances, exceeding safety limit of {MAX_PREFAB_EXPANDED_INSTANCES}"
                        ),
                    ));
                    continue;
                }

                depths.insert(id.clone(), depth);
                expanded_counts.insert(id.clone(), total_instances);

                match build_effective_prefab(&raw, &catalog.prefabs, config) {
                    Ok((eff_dom, eff_root, child_hash)) => {
                        catalog.prefabs.insert(
                            id.clone(),
                            CanonicalPrefab {
                                id,
                                path: raw.path,
                                dom: raw.dom,
                                root_model_ref: raw.root_model_ref,
                                effective_dom: Some((eff_dom, eff_root)),
                                nested_deps,
                                child_hash,
                            },
                        );
                    }
                    Err(err) => {
                        diagnostics.push(Diagnostic::error(
                            "PREFAB_HYDRATE_ERROR",
                            raw.path.display().to_string(),
                            format!("failed to expand nested prefab '{id}': {err}"),
                        ));
                    }
                }
            }
        }

        diagnostics.sort_by(|a, b| {
            (&a.instance_path, &a.code, &a.message).cmp(&(&b.instance_path, &b.code, &b.message))
        });

        (catalog, diagnostics)
    }

    /// Return a map of `prefab_id -> canonical child_hash`.
    pub fn child_hashes(&self) -> HashMap<String, String> {
        self.prefabs
            .iter()
            .map(|(id, p)| (id.clone(), p.child_hash.clone()))
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
fn dfs_prefab_deps(
    node: &str,
    deps: &BTreeMap<String, Vec<String>>,
    raw_prefabs: &BTreeMap<String, LoadedRawPrefab>,
    state: &mut HashMap<String, u8>,
    stack: &mut Vec<String>,
    poisoned: &mut HashSet<String>,
    topo_order: &mut Vec<String>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    state.insert(node.to_string(), 1);
    stack.push(node.to_string());

    if let Some(children) = deps.get(node) {
        for dep in children {
            if !raw_prefabs.contains_key(dep) {
                poisoned.insert(node.to_string());
                continue;
            }
            match state.get(dep).copied().unwrap_or(0) {
                0 => {
                    dfs_prefab_deps(
                        dep,
                        deps,
                        raw_prefabs,
                        state,
                        stack,
                        poisoned,
                        topo_order,
                        diagnostics,
                    );
                    if poisoned.contains(dep) {
                        poisoned.insert(node.to_string());
                    }
                }
                1 => {
                    if let Some(pos) = stack.iter().position(|x| x == dep) {
                        let mut cycle = stack[pos..].to_vec();
                        cycle.push(dep.clone());
                        for item in &stack[pos..] {
                            poisoned.insert(item.clone());
                        }
                        poisoned.insert(node.to_string());
                        let target_path = raw_prefabs
                            .get(dep)
                            .map(|r| r.path.display().to_string())
                            .unwrap_or_else(|| dep.clone());
                        diagnostics.push(Diagnostic::error(
                            "PREFAB_CYCLE",
                            target_path,
                            format!("prefab dependency cycle detected: {}", cycle.join(" -> ")),
                        ));
                    }
                }
                _ => {
                    if poisoned.contains(dep) {
                        poisoned.insert(node.to_string());
                    }
                }
            }
        }
    }

    stack.pop();
    state.insert(node.to_string(), 2);
    if !poisoned.contains(node) {
        topo_order.push(node.to_string());
    }
}

fn build_effective_prefab(
    raw: &LoadedRawPrefab,
    prefabs: &BTreeMap<String, CanonicalPrefab>,
    config: &TotemConfig,
) -> Result<(WeakDom, Ref, String), TotemError> {
    let (mut eff_dom, eff_root) = clone_model_dom(&raw.dom, raw.root_model_ref, false)?;
    hydrate_nested_children_for_catalog(&mut eff_dom, eff_root, prefabs, config)?;
    let child_hash = compute_child_hash_with_attr(&eff_dom, eff_root, &config.attribute_name)?;
    Ok((eff_dom, eff_root, child_hash))
}

fn load_raw_prefab(path: &Path, prefab_dir: &Path, config: &TotemConfig) -> Option<PrefabLoadItem> {
    let rel = path.strip_prefix(prefab_dir).ok()?;
    let rel_no_ext = rel.with_extension("");
    let id = rel_no_ext
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");

    if let Err(err) = validate_prefab_id(&id) {
        return Some(PrefabLoadItem::Err(Diagnostic::error(
            "INVALID_PREFAB_ID",
            path.display().to_string(),
            format!("invalid canonical prefab path '{id}': {err}"),
        )));
    }

    let dom = match read_binary_file(path) {
        Ok(dom) => dom,
        Err(err) => {
            return Some(PrefabLoadItem::Err(Diagnostic::error(
                "PREFAB_DESERIALIZE_ERROR",
                path.display().to_string(),
                format!("failed to deserialize prefab '{id}': {err}"),
            )));
        }
    };

    let root_children = dom.root().children();
    if root_children.len() != 1 {
        return Some(PrefabLoadItem::Err(Diagnostic::error(
            "PREFAB_INVALID_ROOT",
            path.display().to_string(),
            format!(
                "canonical prefab '{id}' must contain exactly 1 root Model, found {} root instances",
                root_children.len()
            ),
        )));
    }

    let root_model_ref = root_children[0];
    let Some(root_model) = dom.get_by_ref(root_model_ref) else {
        return Some(PrefabLoadItem::Err(Diagnostic::error(
            "PREFAB_INVALID_ROOT",
            path.display().to_string(),
            format!("canonical prefab '{id}' root referent missing"),
        )));
    };
    if root_model.class != "Model" {
        return Some(PrefabLoadItem::Err(Diagnostic::error(
            "PREFAB_INVALID_ROOT",
            path.display().to_string(),
            format!(
                "canonical prefab '{id}' root must be a Model, found '{}'",
                root_model.class
            ),
        )));
    }

    let nested_refs = match collect_nested_prefab_refs(&dom, root_model_ref, &config.attribute_name)
    {
        Ok(refs) => refs,
        Err(err) => {
            return Some(PrefabLoadItem::Err(Diagnostic::error(
                "INVALID_PREFAB_ID",
                path.display().to_string(),
                format!("prefab '{id}': {err}"),
            )));
        }
    };

    match find_cross_boundary_nested_refs(&dom, root_model_ref, &config.attribute_name) {
        Ok(cross) if !cross.is_empty() => {
            let first = &cross[0];
            return Some(PrefabLoadItem::Err(Diagnostic::error(
                "DANGLING_REF",
                format!(
                    "{}:{}.{}",
                    path.display(),
                    first.instance_path,
                    first.property_name
                ),
                format!(
                    "Ref target {} crosses nested prefab boundary",
                    first.target_ref
                ),
            )));
        }
        Ok(_) => {}
        Err(err) => {
            return Some(PrefabLoadItem::Err(Diagnostic::error(
                "INVALID_PREFAB_ID",
                path.display().to_string(),
                format!("prefab '{id}': {err}"),
            )));
        }
    }

    let (own_node_count, direct_nested_occurrences) = match collect_own_count_and_direct_occurrences(
        &dom,
        root_model_ref,
        &config.attribute_name,
    ) {
        Ok(res) => res,
        Err(err) => {
            return Some(PrefabLoadItem::Err(Diagnostic::error(
                "INVALID_PREFAB_ID",
                path.display().to_string(),
                format!("prefab '{id}': {err}"),
            )));
        }
    };

    Some(PrefabLoadItem::Ok(LoadedRawPrefab {
        id,
        path: path.to_path_buf(),
        dom,
        root_model_ref,
        nested_refs,
        own_node_count,
        direct_nested_occurrences,
    }))
}

fn collect_own_count_and_direct_occurrences(
    dom: &WeakDom,
    root_model_ref: Ref,
    attr_name: &str,
) -> Result<(usize, Vec<String>), TotemError> {
    fn walk(
        dom: &WeakDom,
        node_ref: Ref,
        root_model_ref: Ref,
        attr_name: &str,
        own_count: &mut usize,
        occurrences: &mut Vec<String>,
    ) -> Result<(), TotemError> {
        let Some(inst) = dom.get_by_ref(node_ref) else {
            return Ok(());
        };
        if node_ref != root_model_ref
            && let Some(id) = get_prefab_id_attr(inst, attr_name)?
        {
            occurrences.push(id.to_string());
            return Ok(());
        }
        *own_count += 1;
        for &child in inst.children() {
            walk(
                dom,
                child,
                root_model_ref,
                attr_name,
                own_count,
                occurrences,
            )?;
        }
        Ok(())
    }

    let mut own_count = 0usize;
    let mut occurrences = Vec::new();
    walk(
        dom,
        root_model_ref,
        root_model_ref,
        attr_name,
        &mut own_count,
        &mut occurrences,
    )?;
    Ok((own_count, occurrences))
}

/// Collect all descendant `PrefabId` references under `root_model_ref` (excluding `root_model_ref`),
/// returning `(full_path, prefab_id)` pairs in traversal order.
pub fn collect_nested_prefab_refs(
    dom: &WeakDom,
    root_model_ref: Ref,
    attr_name: &str,
) -> Result<Vec<(String, String)>, TotemError> {
    let mut found = Vec::new();
    for desc in dom.descendants_of(root_model_ref).skip(1) {
        if let Some(id) = get_prefab_id_attr(desc, attr_name)? {
            found.push((dom.full_path_of(desc.referent(), "/"), id.to_string()));
        }
    }
    Ok(found)
}

/// Check if `start_id` can reach any cycle in `deps`, returning the cycle path if one exists.
pub fn find_cycle_reachable_from(
    start_id: &str,
    deps: &BTreeMap<String, Vec<String>>,
) -> Option<Vec<String>> {
    fn walk(
        node: &str,
        deps: &BTreeMap<String, Vec<String>>,
        state: &mut HashMap<String, u8>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        state.insert(node.to_string(), 1);
        stack.push(node.to_string());
        if let Some(children) = deps.get(node) {
            for dep in children {
                match state.get(dep).copied().unwrap_or(0) {
                    0 => {
                        if let Some(cycle) = walk(dep, deps, state, stack) {
                            return Some(cycle);
                        }
                    }
                    1 => {
                        if let Some(pos) = stack.iter().position(|x| x == dep) {
                            let mut cycle = stack[pos..].to_vec();
                            cycle.push(dep.clone());
                            return Some(cycle);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(node.to_string(), 2);
        None
    }

    let mut state = HashMap::new();
    let mut stack = Vec::new();
    walk(start_id, deps, &mut state, &mut stack)
}
