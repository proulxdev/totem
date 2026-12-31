use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use rbx_dom_weak::WeakDom;
use rbx_types::Ref;
use serde_json::json;
use walkdir::WalkDir;

use crate::catalog::{PrefabCatalog, collect_nested_prefab_refs, find_cycle_reachable_from};
use crate::config::TotemConfig;
use crate::diagnostics::{CommandOutcome, Diagnostic, EXIT_FAILURE, Severity};
use crate::dom::{
    TOTEM_CHILD_HASH_ATTR, find_cross_boundary_nested_refs, find_dangling_refs,
    find_dom_duplicate_unique_ids, get_attr_string, get_attributes, get_prefab_id_attr,
    is_collapsed_pivot_stub, prefab_id_to_path, read_binary_file, scan_binary_duplicate_unique_ids,
    try_find_instance_by_path,
};

#[derive(Debug, Clone)]
pub struct ValidateOptions {
    pub paths: Vec<PathBuf>,
}

fn collect_banned_classes_in_subtree(
    dom: &WeakDom,
    root_ref: Ref,
    banned: &BTreeSet<String>,
    seen: &mut HashSet<Ref>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if banned.is_empty() {
        return;
    }
    for inst in dom.descendants_of(root_ref) {
        let r = inst.referent();
        if r == dom.root_ref() || !seen.insert(r) {
            continue;
        }
        if banned.contains(inst.class.as_str()) {
            diagnostics.push(Diagnostic::error(
                "BANNED_CLASS",
                dom.full_path_of(r, "/"),
                format!("instance uses banned class '{}'", inst.class),
            ));
        }
    }
}

/// Validate canonical prefabs inside a loaded catalog against `banned_classes`.
///
/// Kept separate from `PrefabCatalog::load` so `promote` and `dehydrate --force`
/// can still repair or overwrite an existing prefab that contains a banned class.
pub fn validate_catalog_banned_classes(
    catalog: &PrefabCatalog,
    config: &TotemConfig,
) -> Vec<Diagnostic> {
    let banned = config.effective_banned_classes();
    if banned.is_empty() {
        return Vec::new();
    }

    let mut diagnostics = Vec::new();
    for canonical in catalog.prefabs.values() {
        let mut seen = HashSet::new();
        let mut local = Vec::new();
        collect_banned_classes_in_subtree(
            &canonical.dom,
            canonical.dom.root_ref(),
            &banned,
            &mut seen,
            &mut local,
        );
        for mut diag in local {
            diag.instance_path = if diag.instance_path.is_empty() {
                canonical.path.display().to_string()
            } else {
                format!("{}:{}", canonical.path.display(), diag.instance_path)
            };
            diagnostics.push(diag);
        }
    }
    diagnostics
}

/// Validate an in-memory `WeakDom` (used before writing outputs in `hydrate` and `promote`).
///
/// For model files (`is_model == true`), `banned_classes` is checked across the full model tree.
/// For place files (`is_model == false`), `banned_classes` is scoped to `config.search_roots` so
/// Rojo-managed scripts under `ServerScriptService`, `ReplicatedStorage`, etc. are permitted.
pub fn validate_dom_in_memory(
    dom: &WeakDom,
    config: &TotemConfig,
    is_model: bool,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let banned = config.effective_banned_classes();
    let mut seen_refs = HashSet::new();

    if is_model {
        collect_banned_classes_in_subtree(
            dom,
            dom.root_ref(),
            &banned,
            &mut seen_refs,
            &mut diagnostics,
        );
    } else {
        for search_root in &config.search_roots {
            if let Some(root_ref) = try_find_instance_by_path(dom, search_root) {
                collect_banned_classes_in_subtree(
                    dom,
                    root_ref,
                    &banned,
                    &mut seen_refs,
                    &mut diagnostics,
                );
            }
        }
    }

    for dup in find_dom_duplicate_unique_ids(dom) {
        diagnostics.push(Diagnostic::error(
            "DUPLICATE_UNIQUE_ID",
            dup.instance_path,
            format!(
                "duplicate UniqueId {} on class '{}'",
                dup.unique_id, dup.class_name
            ),
        ));
    }

    if is_model {
        let root_children = dom.root().children();
        if root_children.len() != 1 {
            diagnostics.push(Diagnostic::error(
                "PREFAB_INVALID_ROOT",
                String::new(),
                format!(
                    "canonical model must contain exactly 1 root Model, found {}",
                    root_children.len()
                ),
            ));
        }
        for &root_ref in root_children {
            let Some(model) = dom.get_by_ref(root_ref) else {
                continue;
            };
            if root_children.len() == 1 && model.class != "Model" {
                diagnostics.push(Diagnostic::error(
                    "PREFAB_INVALID_ROOT",
                    model.name.clone(),
                    format!(
                        "canonical model root must be Model, found '{}'",
                        model.class
                    ),
                ));
            }
            if model.class == "Model" {
                for dangling in find_dangling_refs(dom, root_ref) {
                    diagnostics.push(Diagnostic::error(
                        "DANGLING_REF",
                        format!("{}.{}", dangling.instance_path, dangling.property_name),
                        format!(
                            "Ref target {} resolves outside canonical model subtree",
                            dangling.target_ref
                        ),
                    ));
                }
                match find_cross_boundary_nested_refs(dom, root_ref, &config.attribute_name) {
                    Ok(cross) => {
                        for c in cross {
                            diagnostics.push(Diagnostic::error(
                                "DANGLING_REF",
                                format!("{}.{}", c.instance_path, c.property_name),
                                format!(
                                    "Ref target {} crosses nested prefab boundary",
                                    c.target_ref
                                ),
                            ));
                        }
                    }
                    Err(err) => {
                        diagnostics.push(Diagnostic::error(
                            "INVALID_PREFAB_ID",
                            model.name.clone(),
                            err.to_string(),
                        ));
                    }
                }
            }
        }
    }

    diagnostics
}

pub fn validate(opts: &ValidateOptions, config: &TotemConfig) -> CommandOutcome {
    if let Err(err) = config.validate_ranges() {
        return CommandOutcome::failure(
            EXIT_FAILURE,
            "validate",
            json!({}),
            vec![Diagnostic::error(
                "CONFIG_ERROR",
                String::new(),
                err.to_string(),
            )],
        );
    }

    let prefab_dir = config.resolved_prefab_dir();
    let raw_targets = if opts.paths.is_empty() {
        vec![prefab_dir.clone()]
    } else {
        opts.paths.clone()
    };

    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut validate_catalog_whole = false;

    for target in &raw_targets {
        if !target.exists() {
            diagnostics.push(Diagnostic::error(
                "PATH_NOT_FOUND",
                target.display().to_string(),
                format!("validation target does not exist: {}", target.display()),
            ));
            continue;
        }
        if target.is_file() {
            files.insert(target.clone());
        } else if target.is_dir() {
            if same_canonical_dir(target, &prefab_dir) {
                validate_catalog_whole = true;
            }
            for entry in WalkDir::new(target).sort_by_file_name() {
                match entry {
                    Ok(entry) if entry.file_type().is_file() => {
                        let ext = entry.path().extension().and_then(|e| e.to_str());
                        if matches!(ext, Some("rbxl") | Some("rbxm")) {
                            if entry.path().starts_with(&prefab_dir) {
                                validate_catalog_whole = true;
                            }
                            files.insert(entry.into_path());
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        diagnostics.push(Diagnostic::error(
                            "WALK_ERROR",
                            target.display().to_string(),
                            format!("failed traversing directory: {err}"),
                        ));
                    }
                }
            }
        }
    }

    let catalog_state = if prefab_dir.exists() {
        Some(PrefabCatalog::load_partial(config))
    } else {
        None
    };

    if let Some((_, load_diags)) = &catalog_state {
        if validate_catalog_whole {
            diagnostics.extend(load_diags.iter().cloned());
        } else {
            for diag in load_diags {
                if files.iter().any(|f| diagnostic_matches_file(diag, f)) {
                    diagnostics.push(diag.clone());
                }
            }
        }
    }

    let file_vec: Vec<PathBuf> = files.into_iter().collect();
    let catalog_ref = catalog_state.as_ref().map(|(c, _)| c);
    let per_file_diags: Vec<Vec<Diagnostic>> = file_vec
        .par_iter()
        .map(|file| {
            let mut local = Vec::new();
            validate_single_file(file, config, catalog_ref, &mut local);
            local
        })
        .collect();

    for local in per_file_diags {
        diagnostics.extend(local);
    }

    let diagnostics = dedup_and_sort_diagnostics(diagnostics);
    let error_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warning_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();
    let summary = json!({
        "validated_files": file_vec.len(),
        "errors": error_count,
        "warnings": warning_count,
    });

    if error_count == 0 {
        CommandOutcome::success("validate", summary, diagnostics)
    } else {
        CommandOutcome::failure(EXIT_FAILURE, "validate", summary, diagnostics)
    }
}

fn validate_single_file(
    path: &Path,
    config: &TotemConfig,
    catalog: Option<&PrefabCatalog>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_model = match ext.as_str() {
        "rbxm" => true,
        "rbxl" => false,
        _ => {
            diagnostics.push(Diagnostic::error(
                "UNSUPPORTED_FILE_TYPE",
                path.display().to_string(),
                format!(
                    "unsupported file extension for validation (expected .rbxl or .rbxm): {}",
                    path.display()
                ),
            ));
            return;
        }
    };

    match scan_binary_duplicate_unique_ids(path) {
        Ok(dups) => {
            for dup in dups {
                diagnostics.push(Diagnostic::error(
                    "DUPLICATE_UNIQUE_ID",
                    format!("{}:{}", path.display(), dup.instance_path),
                    format!(
                        "duplicate UniqueId {} on class '{}'",
                        dup.unique_id, dup.class_name
                    ),
                ));
            }
        }
        Err(err) => {
            diagnostics.push(Diagnostic::error(
                "BINARY_SCAN_ERROR",
                path.display().to_string(),
                format!("failed scanning binary file {}: {err}", path.display()),
            ));
            return;
        }
    }

    let dom = match read_binary_file(path) {
        Ok(dom) => dom,
        Err(err) => {
            diagnostics.push(Diagnostic::error(
                "DESERIALIZE_ERROR",
                path.display().to_string(),
                format!("failed to deserialize {}: {err}", path.display()),
            ));
            return;
        }
    };

    for mut diag in validate_dom_in_memory(&dom, config, is_model) {
        diag.instance_path = if diag.instance_path.is_empty() {
            path.display().to_string()
        } else {
            format!("{}:{}", path.display(), diag.instance_path)
        };
        diagnostics.push(diag);
    }

    if is_model {
        validate_model_prefabs(path, &dom, config, catalog, diagnostics);
    } else {
        validate_place_prefabs(path, &dom, config, catalog, diagnostics);
    }
}

fn diagnostic_matches_file(diag: &Diagnostic, file_path: &Path) -> bool {
    let diag_file_str = diag
        .instance_path
        .split(':')
        .next()
        .unwrap_or(&diag.instance_path);
    let diag_path = Path::new(diag_file_str);
    if diag_path == file_path {
        return true;
    }
    match (diag_path.canonicalize(), file_path.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn validate_model_prefabs(
    path: &Path,
    dom: &WeakDom,
    config: &TotemConfig,
    catalog: Option<&PrefabCatalog>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let root_children = dom.root().children();
    if root_children.len() != 1 {
        return;
    }
    let root_ref = root_children[0];
    if dom.get_by_ref(root_ref).is_some_and(|i| i.class != "Model") {
        return;
    }

    match collect_nested_prefab_refs(dom, root_ref, &config.attribute_name) {
        Ok(nested_refs) => {
            let mut unique_nested = BTreeSet::new();
            for (nested_path, nested_id) in nested_refs {
                unique_nested.insert(nested_id.clone());
                let inst_path = format!("{}:{nested_path}", path.display());
                verify_prefab_target_exists(&nested_id, &inst_path, config, catalog, diagnostics);
            }
            for desc in dom.descendants_of(root_ref).skip(1) {
                if let Ok(Some(nested_id)) = get_prefab_id_attr(desc, &config.attribute_name) {
                    let has_child_hash = get_attributes(desc)
                        .and_then(|a| get_attr_string(a, TOTEM_CHILD_HASH_ATTR).ok().flatten())
                        .is_some();
                    if !is_collapsed_pivot_stub(dom, desc.referent()) || has_child_hash {
                        let nested_path = dom.full_path_of(desc.referent(), "/");
                        diagnostics.push(Diagnostic::warning(
                            "UNCOLLAPSED_NESTED_PREFAB",
                            format!("{}:{nested_path}", path.display()),
                            format!(
                                "nested prefab '{nested_id}' is not collapsed to a pivot stub; save composite prefabs with `totem promote` instead of Studio 'Save to File' so inherited defaults do not act as sticky overrides"
                            ),
                        ));
                    }
                }
            }
            if !unique_nested.is_empty()
                && let Some(cat) = catalog
            {
                let mut deps: BTreeMap<String, Vec<String>> = cat.raw_deps.clone();
                let prefab_dir = config.resolved_prefab_dir();
                let start_id = model_prefab_id_if_in_dir(path, &prefab_dir)
                    .unwrap_or_else(|| "<validated>".to_string());
                deps.insert(start_id.clone(), unique_nested.into_iter().collect());
                if let Some(cycle) = find_cycle_reachable_from(&start_id, &deps) {
                    diagnostics.push(Diagnostic::error(
                        "PREFAB_CYCLE",
                        path.display().to_string(),
                        format!("prefab dependency cycle detected: {}", cycle.join(" -> ")),
                    ));
                }
            }
        }
        Err(err) => {
            diagnostics.push(Diagnostic::error(
                "INVALID_PREFAB_ID",
                path.display().to_string(),
                err.to_string(),
            ));
        }
    }
}

fn model_prefab_id_if_in_dir(file_path: &Path, prefab_dir: &Path) -> Option<String> {
    let abs_file = file_path.canonicalize().ok()?;
    let abs_dir = prefab_dir.canonicalize().ok()?;
    let rel = abs_file.strip_prefix(abs_dir).ok()?;
    let rel_no_ext = rel.with_extension("");
    Some(
        rel_no_ext
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

fn validate_place_prefabs(
    path: &Path,
    dom: &WeakDom,
    config: &TotemConfig,
    catalog: Option<&PrefabCatalog>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for &child in dom.root().children() {
        walk_place_prefabs(path, dom, child, false, config, catalog, diagnostics);
    }
}

fn walk_place_prefabs(
    file_path: &Path,
    dom: &WeakDom,
    node_ref: Ref,
    inside_prefab: bool,
    config: &TotemConfig,
    catalog: Option<&PrefabCatalog>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(inst) = dom.get_by_ref(node_ref) else {
        return;
    };
    let inst_path = format!(
        "{}:{}",
        file_path.display(),
        dom.full_path_of(node_ref, "/")
    );

    let prefab_id_opt = match get_prefab_id_attr(inst, &config.attribute_name) {
        Ok(opt) => opt.map(str::to_owned),
        Err(err) => {
            diagnostics.push(Diagnostic::error(
                "INVALID_PREFAB_ID",
                inst_path.clone(),
                err.to_string(),
            ));
            None
        }
    };

    let mut next_inside_prefab = inside_prefab;
    if let Some(prefab_id) = prefab_id_opt {
        verify_prefab_target_exists(&prefab_id, &inst_path, config, catalog, diagnostics);
        if !inside_prefab
            && let Ok(cross) =
                find_cross_boundary_nested_refs(dom, node_ref, &config.attribute_name)
        {
            for c in cross {
                diagnostics.push(Diagnostic::error(
                    "DANGLING_REF",
                    format!(
                        "{}:{}.{}",
                        file_path.display(),
                        c.instance_path,
                        c.property_name
                    ),
                    format!("Ref target {} crosses nested prefab boundary", c.target_ref),
                ));
            }
        }
        next_inside_prefab = true;
    }

    for &child in inst.children() {
        walk_place_prefabs(
            file_path,
            dom,
            child,
            next_inside_prefab,
            config,
            catalog,
            diagnostics,
        );
    }
}

fn verify_prefab_target_exists(
    prefab_id: &str,
    inst_path: &str,
    config: &TotemConfig,
    catalog: Option<&PrefabCatalog>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    if let Some(cat) = catalog {
        if cat.prefabs.contains_key(prefab_id) {
            return;
        }
        if let Some(cycle) = find_cycle_reachable_from(prefab_id, &cat.raw_deps) {
            diagnostics.push(Diagnostic::error(
                "PREFAB_CYCLE",
                inst_path.to_string(),
                format!("prefab dependency cycle detected: {}", cycle.join(" -> ")),
            ));
            return;
        }
    }

    let prefab_dir = config.resolved_prefab_dir();
    match prefab_id_to_path(&prefab_dir, prefab_id) {
        Ok(target_path) => {
            if !target_path.exists() {
                diagnostics.push(Diagnostic::error(
                    "MISSING_PREFAB",
                    inst_path.to_string(),
                    format!(
                        "missing canonical prefab '{prefab_id}' at {}",
                        target_path.display()
                    ),
                ));
            } else if let Err(err) = read_binary_file(&target_path) {
                diagnostics.push(Diagnostic::error(
                    "PREFAB_DESERIALIZE_ERROR",
                    inst_path.to_string(),
                    format!(
                        "failed to deserialize canonical prefab '{prefab_id}' ({}): {err}",
                        target_path.display()
                    ),
                ));
            }
        }
        Err(err) => {
            diagnostics.push(Diagnostic::error(
                "INVALID_PREFAB_ID",
                inst_path.to_string(),
                err.to_string(),
            ));
        }
    }
}

fn same_canonical_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn dedup_and_sort_diagnostics(input: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut out = Vec::with_capacity(input.len());
    for diag in input {
        let key = (
            diag.code.clone(),
            diag.instance_path.clone(),
            diag.message.clone(),
        );
        if seen.insert(key) {
            out.push(diag);
        }
    }
    out.sort_by(|a, b| {
        (&a.instance_path, &a.code, &a.message).cmp(&(&b.instance_path, &b.code, &b.message))
    });
    out
}
