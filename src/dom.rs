use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rbx_dom_weak::{Instance, InstanceBuilder, Ustr, WeakDom, ustr};
use rbx_reflection::ClassTag;
use rbx_types::{Attributes, CFrame, Content, ContentType, Ref, Tags, UniqueId, Variant, Vector3};

use crate::cframe::{clean_zero_f32, mul_cframe};
use crate::error::TotemError;

pub const TOTEM_PIVOT_NAME: &str = "_TotemPivot";
pub const TOTEM_CHILD_HASH_ATTR: &str = "TotemChildHash";
pub const ROJO_ID_ATTR: &str = "Rojo_Id";
pub const ROJO_TARGET_PRIMARY_PART_ATTR: &str = "Rojo_Target_PrimaryPart";

const MAX_BINARY_CHUNK_BYTES: usize = 512 * 1024 * 1024;
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteStatus {
    Written,
    Unchanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateUniqueId {
    pub class_name: String,
    pub unique_id: UniqueId,
    pub instance_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanglingRef {
    pub instance_path: String,
    pub property_name: String,
    pub target_ref: Ref,
}

/// Returns `true` if `class_name` is a `BasePart` subclass according to `rbx_reflection_database`.
pub fn is_base_part(class_name: &str) -> bool {
    if let Ok(db) = rbx_reflection_database::get()
        && let (Some(cls), Some(base_part)) =
            (db.classes.get(class_name), db.classes.get("BasePart"))
    {
        return db.has_superclass(cls, base_part);
    }

    matches!(
        class_name,
        "BasePart"
            | "Part"
            | "MeshPart"
            | "WedgePart"
            | "CornerWedgePart"
            | "TrussPart"
            | "SpawnLocation"
            | "Seat"
            | "VehicleSeat"
            | "FlagStand"
            | "SkateboardPlatform"
            | "UnionOperation"
            | "NegateOperation"
            | "PartOperation"
    )
}

/// Returns `true` if `class_name` is marked as a Roblox `Service`.
pub fn is_service_class(class_name: &str) -> bool {
    if let Ok(db) = rbx_reflection_database::get()
        && let Some(cls) = db.classes.get(class_name)
    {
        return cls.tags.contains(&ClassTag::Service);
    }
    false
}

/// Verify `path` has a `.rbxl` or `.rbxm` extension.
pub fn ensure_rbx_extension(path: &Path) -> Result<(), TotemError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("rbxl") | Some("rbxm") => Ok(()),
        Some(other) => Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: format!("unsupported file extension '.{other}' (expected .rbxl or .rbxm)"),
        }),
        None => Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: "missing file extension (expected .rbxl or .rbxm)".to_string(),
        }),
    }
}

/// Deserialize a `.rbxl` or `.rbxm` file from disk into a `WeakDom` with zero-panic validation.
pub fn read_binary_file(path: &Path) -> Result<WeakDom, TotemError> {
    ensure_rbx_extension(path)?;
    let _ = scan_binary_file_internal(path, false)?;

    let file = File::open(path).map_err(|source| TotemError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let reader = BufReader::new(file);

    let res = catch_unwind(AssertUnwindSafe(|| rbx_binary::from_reader(reader)));
    match res {
        Ok(Ok(dom)) => Ok(dom),
        Ok(Err(err)) => Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: err.to_string(),
        }),
        Err(_) => Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: "corrupted Roblox binary file caused decoder panic".to_string(),
        }),
    }
}

/// Serialize `refs` from `dom` into an in-memory binary buffer.
pub fn serialize_binary_to_bytes(
    path_hint: &Path,
    dom: &WeakDom,
    refs: &[Ref],
) -> Result<Vec<u8>, TotemError> {
    let mut buf = Vec::new();
    rbx_binary::to_writer(&mut buf, dom, refs).map_err(|err| TotemError::Serialize {
        path: path_hint.to_path_buf(),
        message: err.to_string(),
    })?;
    Ok(buf)
}

/// Atomically write `bytes` to `path` via a sibling temporary file + flush + sync + rename.
/// When `skip_if_unchanged` is true and the target file already has identical bytes, skips writing.
pub fn write_bytes_atomic(
    path: &Path,
    bytes: &[u8],
    skip_if_unchanged: bool,
) -> Result<WriteStatus, TotemError> {
    if skip_if_unchanged
        && path.is_file()
        && let Ok(existing) = fs::read(path)
        && existing.as_slice() == bytes
    {
        return Ok(WriteStatus::Unchanged);
    }

    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent).map_err(|source| TotemError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("totem_output");
    let tmp_path = parent.join(format!(
        ".{file_name}.totem.tmp.{}.{}",
        std::process::id(),
        seq
    ));

    let write_res = (|| -> Result<(), std::io::Error> {
        let file = File::create(&tmp_path)?;
        let mut writer = BufWriter::new(file);
        writer.write_all(bytes)?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok(())
    })();

    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(TotemError::Io {
            path: tmp_path,
            source,
        });
    }

    if let Err(source) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(TotemError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    Ok(WriteStatus::Written)
}

/// Atomically serialize `refs` from `dom` to `path`.
pub fn write_binary_file_atomic(
    path: &Path,
    dom: &WeakDom,
    refs: &[Ref],
    skip_if_unchanged: bool,
) -> Result<WriteStatus, TotemError> {
    let bytes = serialize_binary_to_bytes(path, dom, refs)?;
    write_bytes_atomic(path, &bytes, skip_if_unchanged)
}

/// Atomically write UTF-8 text to `path`, skipping if byte-identical when `skip_if_unchanged` is true.
pub fn write_text_atomic(
    path: &Path,
    content: &str,
    skip_if_unchanged: bool,
) -> Result<WriteStatus, TotemError> {
    write_bytes_atomic(path, content.as_bytes(), skip_if_unchanged)
}

/// Validate a prefab ID string so it cannot escape `prefab_dir` or contain invalid path segments.
pub fn validate_prefab_id(id: &str) -> Result<(), TotemError> {
    if id.is_empty() {
        return Err(TotemError::InvalidArgument(
            "prefab ID cannot be empty".to_string(),
        ));
    }
    if id.contains('\0') || id.contains('\\') || id.contains(':') {
        return Err(TotemError::InvalidArgument(format!(
            "invalid characters in prefab ID '{id}'"
        )));
    }
    if id.starts_with('/') || id.ends_with('/') {
        return Err(TotemError::InvalidArgument(format!(
            "prefab ID '{id}' cannot start or end with '/'"
        )));
    }
    if id.ends_with(".rbxm") || id.ends_with(".rbxl") {
        return Err(TotemError::InvalidArgument(format!(
            "prefab ID '{id}' should not include file extension"
        )));
    }
    for segment in id.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(TotemError::InvalidArgument(format!(
                "prefab ID '{id}' contains invalid path segment '{segment}'"
            )));
        }
    }
    Ok(())
}

/// Compute the canonical `.rbxm` path for `prefab_id` under `prefab_dir`.
pub fn prefab_id_to_path(prefab_dir: &Path, prefab_id: &str) -> Result<PathBuf, TotemError> {
    validate_prefab_id(prefab_id)?;
    let mut path = prefab_dir.to_path_buf();
    for segment in prefab_id.split('/') {
        path.push(segment);
    }
    path.set_extension("rbxm");
    Ok(path)
}

/// Extract a string attribute value from `Attributes`, accepting both `Variant::String`
/// and `Variant::BinaryString` (since `rbx_types::Attributes` decodes type `0x02` as `BinaryString`).
pub fn get_attr_string<'a>(
    attrs: &'a Attributes,
    key: &str,
) -> Result<Option<&'a str>, TotemError> {
    let Some(val) = attrs.get(key) else {
        return Ok(None);
    };
    match val {
        Variant::String(s) => Ok(Some(s.as_str())),
        Variant::BinaryString(b) => {
            let s = std::str::from_utf8(b.as_ref()).map_err(|e| {
                TotemError::InvalidArgument(format!(
                    "attribute '{key}' is non-UTF-8 BinaryString: {e}"
                ))
            })?;
            Ok(Some(s))
        }
        other => Err(TotemError::InvalidArgument(format!(
            "attribute '{key}' must be String, found {:?}",
            other.ty()
        ))),
    }
}

/// Extract a string `PrefabId` attribute value if present; errors if non-string or invalid.
pub fn get_prefab_id_attr<'a>(
    inst: &'a Instance,
    attr_name: &str,
) -> Result<Option<&'a str>, TotemError> {
    if inst.class != "Model" {
        return Ok(None);
    }
    let Some(attrs) = get_attributes(inst) else {
        return Ok(None);
    };
    let Some(s) = get_attr_string(attrs, attr_name)? else {
        return Ok(None);
    };
    validate_prefab_id(s)?;
    Ok(Some(s))
}

#[inline]
pub fn get_attributes(inst: &Instance) -> Option<&Attributes> {
    match inst.properties.get(&ustr("Attributes")) {
        Some(Variant::Attributes(attrs)) => Some(attrs),
        _ => None,
    }
}

#[inline]
pub fn get_attributes_mut(inst: &mut Instance) -> &mut Attributes {
    let key = ustr("Attributes");
    if !matches!(inst.properties.get(&key), Some(Variant::Attributes(_))) {
        inst.properties
            .insert(key, Variant::Attributes(Attributes::new()));
    }
    match inst.properties.get_mut(&key) {
        Some(Variant::Attributes(attrs)) => attrs,
        _ => unreachable!(),
    }
}

#[inline]
pub fn get_tags(inst: &Instance) -> Option<&Tags> {
    match inst.properties.get(&ustr("Tags")) {
        Some(Variant::Tags(tags)) => Some(tags),
        _ => None,
    }
}

/// Sort and deduplicate tags deterministically.
pub fn sorted_dedup_tags(tags: &Tags) -> Tags {
    let unique: BTreeSet<String> = tags.iter().map(str::to_owned).collect();
    Tags::from(unique.into_iter().collect::<Vec<_>>())
}

/// Extract `BasePart.CFrame` or `Attachment.CFrame` if present.
#[inline]
pub fn get_cframe(inst: &Instance) -> Option<CFrame> {
    match inst.properties.get(&ustr("CFrame")) {
        Some(Variant::CFrame(cf)) => Some(*cf),
        _ => None,
    }
}

/// Extract `BasePart.Size` (or alias `size`) if present.
#[inline]
pub fn get_part_size(inst: &Instance) -> Option<Vector3> {
    if let Some(Variant::Vector3(v)) = inst.properties.get(&ustr("Size")) {
        return Some(*v);
    }
    if let Some(Variant::Vector3(v)) = inst.properties.get(&ustr("size")) {
        return Some(*v);
    }
    None
}

/// Extract `Model.WorldPivotData` if set to `Some(cf)`.
#[inline]
pub fn get_world_pivot_data(inst: &Instance) -> Option<CFrame> {
    match inst.properties.get(&ustr("WorldPivotData")) {
        Some(Variant::OptionalCFrame(Some(cf))) | Some(Variant::CFrame(cf)) => Some(*cf),
        _ => None,
    }
}

/// Compute Roblox Studio's actual Model pivot precedence:
/// 1. `Model.PrimaryPart`: `primary.CFrame * primary.PivotOffset` (defaulting `PivotOffset` to identity)
/// 2. `Model.WorldPivotData` when `OptionalCFrame::Some(cf)`
/// 3. World-aligned AABB center of all descendant `BasePart`s, or `CFrame::identity()` if empty.
pub fn resolve_model_pivot(dom: &WeakDom, model_ref: Ref) -> CFrame {
    let Some(model) = dom.get_by_ref(model_ref) else {
        return CFrame::identity();
    };

    // 1. PrimaryPart
    if let Some(Variant::Ref(primary_ref)) = model.properties.get(&ustr("PrimaryPart"))
        && primary_ref.is_some()
        && let Some(primary) = dom.get_by_ref(*primary_ref)
        && is_base_part(primary.class.as_str())
        && let Some(part_cf) = get_cframe(primary)
    {
        let pivot_offset = match primary.properties.get(&ustr("PivotOffset")) {
            Some(Variant::CFrame(po)) => *po,
            Some(Variant::OptionalCFrame(Some(po))) => *po,
            _ => CFrame::identity(),
        };
        return mul_cframe(part_cf, pivot_offset);
    }

    // 2. WorldPivotData
    if let Some(wp) = get_world_pivot_data(model) {
        return wp;
    }

    // 3. World-aligned AABB center over all descendant BaseParts
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut min_z = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut max_z = f64::NEG_INFINITY;
    let mut found_part = false;

    for desc in dom.descendants_of(model_ref).skip(1) {
        if !is_base_part(desc.class.as_str()) {
            continue;
        }
        let cf = get_cframe(desc).unwrap_or_else(CFrame::identity);
        let size = get_part_size(desc).unwrap_or_else(|| Vector3::new(0.0, 0.0, 0.0));
        let half = Vector3::new(size.x * 0.5, size.y * 0.5, size.z * 0.5);

        let r = cf.orientation;
        let ex = (r.x.x.abs() as f64) * (half.x as f64)
            + (r.x.y.abs() as f64) * (half.y as f64)
            + (r.x.z.abs() as f64) * (half.z as f64);
        let ey = (r.y.x.abs() as f64) * (half.x as f64)
            + (r.y.y.abs() as f64) * (half.y as f64)
            + (r.y.z.abs() as f64) * (half.z as f64);
        let ez = (r.z.x.abs() as f64) * (half.x as f64)
            + (r.z.y.abs() as f64) * (half.y as f64)
            + (r.z.z.abs() as f64) * (half.z as f64);

        let px = cf.position.x as f64;
        let py = cf.position.y as f64;
        let pz = cf.position.z as f64;

        min_x = min_x.min(px - ex);
        min_y = min_y.min(py - ey);
        min_z = min_z.min(pz - ez);
        max_x = max_x.max(px + ex);
        max_y = max_y.max(py + ey);
        max_z = max_z.max(pz + ez);
        found_part = true;
    }

    if !found_part {
        return CFrame::identity();
    }

    CFrame::new(
        Vector3::new(
            clean_zero_f32(((min_x + max_x) * 0.5) as f32),
            clean_zero_f32(((min_y + max_y) * 0.5) as f32),
            clean_zero_f32(((min_z + max_z) * 0.5) as f32),
        ),
        rbx_types::Matrix3::identity(),
    )
}

/// Find an instance by slash-delimited path from the DataModel root.
pub fn find_instance_by_path(dom: &WeakDom, path: &str) -> Result<Ref, TotemError> {
    let trimmed = path.trim().trim_start_matches('/');
    let trimmed = trimmed.strip_prefix("game/").unwrap_or(trimmed);
    if trimmed.is_empty() {
        return Ok(dom.root_ref());
    }

    let mut current = dom.root_ref();
    for segment in trimmed.split('/').filter(|s| !s.is_empty()) {
        let parent = dom.get_by_ref(current).ok_or_else(|| {
            TotemError::NotFound(format!("missing parent while resolving '{path}'"))
        })?;
        let mut matches = parent
            .children()
            .iter()
            .copied()
            .filter(|&child_ref| dom.get_by_ref(child_ref).is_some_and(|c| c.name == segment));
        let first = matches.next().ok_or_else(|| {
            TotemError::NotFound(format!(
                "instance path not found: '{path}' (missing '{segment}')"
            ))
        })?;
        if matches.next().is_some() {
            return Err(TotemError::InvalidArgument(format!(
                "ambiguous instance path '{path}': multiple children named '{segment}'"
            )));
        }
        current = first;
    }
    Ok(current)
}

/// Try to resolve an existing path without creating missing instances.
pub fn try_find_instance_by_path(dom: &WeakDom, path: &str) -> Option<Ref> {
    let trimmed = path.trim().trim_start_matches('/');
    let trimmed = trimmed.strip_prefix("game/").unwrap_or(trimmed);
    if trimmed.is_empty() {
        return Some(dom.root_ref());
    }

    let mut current = dom.root_ref();
    for segment in trimmed.split('/').filter(|s| !s.is_empty()) {
        let parent = dom.get_by_ref(current)?;
        let next = parent
            .children()
            .iter()
            .copied()
            .find(|&child_ref| dom.get_by_ref(child_ref).is_some_and(|c| c.name == segment))?;
        current = next;
    }
    Some(current)
}

/// Destroy the instance at `path` if it exists (cannot destroy DataModel root).
pub fn destroy_path_if_exists(dom: &mut WeakDom, path: &str) -> bool {
    if let Some(target_ref) = try_find_instance_by_path(dom, path)
        && target_ref != dom.root_ref()
    {
        dom.destroy(target_ref);
        return true;
    }
    false
}

/// Resolve or create intermediate containers for `path`, replacing the final segment with a clean `Folder`.
pub fn recreate_folder_at_path(dom: &mut WeakDom, path: &str) -> Result<Ref, TotemError> {
    let trimmed = path.trim().trim_start_matches('/');
    let trimmed = trimmed.strip_prefix("game/").unwrap_or(trimmed);
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return Err(TotemError::InvalidArgument(
            "target path cannot be empty".to_string(),
        ));
    }

    let mut current = dom.root_ref();
    for (idx, &segment) in segments.iter().enumerate() {
        let is_last = idx + 1 == segments.len();
        let existing = dom.get_by_ref(current).and_then(|parent| {
            parent
                .children()
                .iter()
                .copied()
                .find(|&c| dom.get_by_ref(c).is_some_and(|inst| inst.name == segment))
        });

        if is_last {
            if let Some(old_ref) = existing {
                dom.destroy(old_ref);
            }
            let builder = InstanceBuilder::new("Folder").with_name(segment);
            return Ok(dom.insert(current, builder));
        } else if let Some(child_ref) = existing {
            current = child_ref;
        } else {
            let class_name = if idx == 0 && is_service_class(segment) {
                segment
            } else {
                "Folder"
            };
            let builder = InstanceBuilder::new(class_name).with_name(segment);
            current = dom.insert(current, builder);
        }
    }

    Err(TotemError::InvalidArgument(
        "target path resolution failed".to_string(),
    ))
}

/// Clear all children of `parent_ref`.
pub fn clear_children(dom: &mut WeakDom, parent_ref: Ref) {
    let children: Vec<Ref> = dom
        .get_by_ref(parent_ref)
        .map(|inst| inst.children().to_vec())
        .unwrap_or_default();
    for child in children {
        dom.destroy(child);
    }
}

/// Set `Model.WorldPivotData` and explicitly set `NeedsPivotMigration = false` so
/// Roblox Studio honors the pivot instead of migrating it to the AABB center on open.
pub fn set_model_world_pivot(model: &mut rbx_dom_weak::Instance, pivot: CFrame) {
    model
        .properties
        .insert(ustr("WorldPivotData"), Variant::OptionalCFrame(Some(pivot)));
    model
        .properties
        .insert(ustr("NeedsPivotMigration"), Variant::Bool(false));
}

/// Insert a deterministic `_TotemPivot` anchor `Part` inside `model_ref` and bind
/// `Model.PrimaryPart` and `Model.WorldPivotData`.
pub fn insert_totem_pivot_stub(dom: &mut WeakDom, model_ref: Ref, pivot: CFrame) -> Ref {
    let pivot_builder = InstanceBuilder::new("Part")
        .with_name(TOTEM_PIVOT_NAME)
        .with_property("Anchored", true)
        .with_property("CanCollide", false)
        .with_property("CanTouch", false)
        .with_property("CanQuery", false)
        .with_property("CastShadow", false)
        .with_property("Transparency", 1.0_f32)
        .with_property("Size", Vector3::new(0.2, 0.2, 0.2))
        .with_property("CFrame", pivot);
    let pivot_ref = dom.insert(model_ref, pivot_builder);

    if let Some(model) = dom.get_by_ref_mut(model_ref) {
        model
            .properties
            .insert(ustr("PrimaryPart"), Variant::Ref(pivot_ref));
        set_model_world_pivot(model, pivot);
    }
    pivot_ref
}

/// Deep-clone the children of `src_root_ref` (from `source`) under `dst_root_ref` (in `dest`),
/// returning an `old_ref -> new_ref` map covering `src_root_ref -> dst_root_ref` and all cloned descendants.
pub fn clone_children_into(
    source: &WeakDom,
    src_root_ref: Ref,
    dest: &mut WeakDom,
    dst_root_ref: Ref,
    strip_unique_id: bool,
    reject_external_refs: bool,
) -> Result<HashMap<Ref, Ref>, TotemError> {
    let mut ref_map: HashMap<Ref, Ref> = HashMap::new();
    ref_map.insert(src_root_ref, dst_root_ref);

    let mut cloned_nodes: Vec<Ref> = Vec::new();
    let mut queue: VecDeque<(Ref, Ref)> = VecDeque::new();

    if let Some(src_root) = source.get_by_ref(src_root_ref) {
        for &child_ref in src_root.children() {
            queue.push_back((dst_root_ref, child_ref));
        }
    }

    while let Some((dst_parent, src_child)) = queue.pop_front() {
        let src_inst = source.get_by_ref(src_child).ok_or_else(|| {
            TotemError::NotFound("missing source instance during deep clone".to_string())
        })?;

        let mut builder = InstanceBuilder::new(src_inst.class).with_name(src_inst.name.clone());
        for (&prop_name, prop_val) in &src_inst.properties {
            if strip_unique_id && prop_name.as_str() == "UniqueId" {
                continue;
            }
            builder.add_property(prop_name, prop_val.clone());
        }
        let new_ref = builder.referent();
        dest.insert(dst_parent, builder);

        ref_map.insert(src_child, new_ref);
        cloned_nodes.push(new_ref);

        for &grandchild in src_inst.children() {
            queue.push_back((new_ref, grandchild));
        }
    }

    for node_ref in cloned_nodes {
        let inst_path = dest.full_path_of(node_ref, "/");
        if let Some(inst) = dest.get_by_ref_mut(node_ref) {
            remap_instance_refs(inst, &inst_path, &ref_map, reject_external_refs)?;
        }
    }

    Ok(ref_map)
}

/// Remap all `Variant::Ref` and `Variant::Content(Object)` properties on `inst` according to `ref_map`.
pub fn remap_instance_refs(
    inst: &mut Instance,
    inst_path: &str,
    ref_map: &HashMap<Ref, Ref>,
    reject_external_refs: bool,
) -> Result<(), TotemError> {
    for (&prop_name, val) in &mut inst.properties {
        match val {
            Variant::Ref(target) => {
                if target.is_some() {
                    if let Some(&mapped) = ref_map.get(target) {
                        *target = mapped;
                    } else if reject_external_refs {
                        return Err(TotemError::InvalidArgument(format!(
                            "external Ref in {inst_path}.{prop_name} points outside the canonical subtree"
                        )));
                    } else {
                        *target = Ref::none();
                    }
                }
            }
            Variant::Content(content) => {
                if let ContentType::Object(target) = content.value()
                    && target.is_some()
                {
                    if let Some(&mapped) = ref_map.get(target) {
                        *content = Content::from_referent(mapped);
                    } else if reject_external_refs {
                        return Err(TotemError::InvalidArgument(format!(
                            "external Content object Ref in {inst_path}.{prop_name} points outside the canonical subtree"
                        )));
                    } else {
                        *content = Content::none();
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Check that every `Variant::Ref` and `ContentType::Object` within `subtree_root` resolves
/// strictly inside `subtree_root` (within `dom`).
pub fn find_dangling_refs(dom: &WeakDom, subtree_root: Ref) -> Vec<DanglingRef> {
    let valid_refs: HashSet<Ref> = dom
        .descendants_of(subtree_root)
        .map(|inst| inst.referent())
        .collect();
    let mut errors = Vec::new();

    for inst in dom.descendants_of(subtree_root) {
        let inst_path = dom.full_path_of(inst.referent(), "/");
        for (&prop_name, val) in &inst.properties {
            let target = match val {
                Variant::Ref(r) if r.is_some() => Some(*r),
                Variant::Content(c) => c.as_object().filter(|r| r.is_some()),
                _ => None,
            };
            if let Some(target_ref) = target
                && !valid_refs.contains(&target_ref)
            {
                errors.push(DanglingRef {
                    instance_path: inst_path.clone(),
                    property_name: prop_name.to_string(),
                    target_ref,
                });
            }
        }
    }
    errors
}

/// Clone the single root instance `root_model_ref` and its entire subtree into a fresh `WeakDom`.
pub fn clone_model_dom(
    source: &WeakDom,
    root_model_ref: Ref,
    strip_unique_id: bool,
) -> Result<(WeakDom, Ref), TotemError> {
    let root_inst = source.get_by_ref(root_model_ref).ok_or_else(|| {
        TotemError::NotFound("missing source root instance during model clone".to_string())
    })?;
    let mut dest = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut root_builder = InstanceBuilder::new(root_inst.class).with_name(root_inst.name.clone());
    for (&prop_name, prop_val) in &root_inst.properties {
        if strip_unique_id && prop_name.as_str() == "UniqueId" {
            continue;
        }
        root_builder.add_property(prop_name, prop_val.clone());
    }
    let dest_root_ref = dest.insert(dest.root_ref(), root_builder);
    let ref_map = clone_children_into(
        source,
        root_model_ref,
        &mut dest,
        dest_root_ref,
        strip_unique_id,
        false,
    )?;
    let root_path = dest.full_path_of(dest_root_ref, "/");
    if let Some(root_mut) = dest.get_by_ref_mut(dest_root_ref) {
        remap_instance_refs(root_mut, &root_path, &ref_map, false)?;
    }
    Ok((dest, dest_root_ref))
}

/// Returns `true` when `model_ref` has no children or only a single `_TotemPivot` `Part`.
pub fn is_collapsed_pivot_stub(dom: &WeakDom, model_ref: Ref) -> bool {
    let Some(model) = dom.get_by_ref(model_ref) else {
        return false;
    };
    let children = model.children();
    if children.is_empty() {
        return true;
    }
    if children.len() == 1
        && let Some(child) = dom.get_by_ref(children[0])
    {
        return child.class == "Part" && child.name == TOTEM_PIVOT_NAME;
    }
    false
}

/// Check nested-prefab reference isolation under `root_ref`:
/// - For `root_ref` (`is_top_root = true`), instances outside nested prefabs must not reference
///   strict descendants inside any nested prefab (referencing the nested `Model` itself is allowed).
/// - For every nested `PrefabId` model `N`, instances owned by `N` (including `N` itself) must
///   resolve strictly within `N`'s own scope (excluding strict descendants of deeper nested prefabs).
pub fn find_cross_boundary_nested_refs(
    dom: &WeakDom,
    root_ref: Ref,
    attr_name: &str,
) -> Result<Vec<DanglingRef>, TotemError> {
    let mut errors = Vec::new();
    check_scope_refs_recursive(dom, root_ref, true, attr_name, &mut errors)?;
    Ok(errors)
}

fn check_scope_refs_recursive(
    dom: &WeakDom,
    scope_root: Ref,
    is_top_root: bool,
    attr_name: &str,
    errors: &mut Vec<DanglingRef>,
) -> Result<(), TotemError> {
    let mut scope_targets: HashSet<Ref> = HashSet::new();
    let mut scope_sources: Vec<Ref> = Vec::new();
    let mut direct_nested_roots: Vec<Ref> = Vec::new();

    collect_scope_nodes(
        dom,
        scope_root,
        scope_root,
        attr_name,
        &mut scope_targets,
        &mut scope_sources,
        &mut direct_nested_roots,
    )?;

    if !direct_nested_roots.is_empty() || !is_top_root {
        let mut forbidden_nested_descendants: HashSet<Ref> = HashSet::new();
        if is_top_root {
            for &nested_root in &direct_nested_roots {
                for desc in dom.descendants_of(nested_root).skip(1) {
                    forbidden_nested_descendants.insert(desc.referent());
                }
            }
        }

        for src_ref in scope_sources {
            let Some(inst) = dom.get_by_ref(src_ref) else {
                continue;
            };
            let inst_path = dom.full_path_of(src_ref, "/");
            for (&prop_name, val) in &inst.properties {
                let target = match val {
                    Variant::Ref(r) if r.is_some() => Some(*r),
                    Variant::Content(c) => c.as_object().filter(|r| r.is_some()),
                    _ => None,
                };
                if let Some(target_ref) = target {
                    let invalid = if is_top_root {
                        forbidden_nested_descendants.contains(&target_ref)
                    } else {
                        !scope_targets.contains(&target_ref)
                    };
                    if invalid {
                        errors.push(DanglingRef {
                            instance_path: inst_path.clone(),
                            property_name: prop_name.to_string(),
                            target_ref,
                        });
                    }
                }
            }
        }
    }

    for nested_root in direct_nested_roots {
        check_scope_refs_recursive(dom, nested_root, false, attr_name, errors)?;
    }
    Ok(())
}

fn collect_scope_nodes(
    dom: &WeakDom,
    node_ref: Ref,
    scope_root: Ref,
    attr_name: &str,
    scope_targets: &mut HashSet<Ref>,
    scope_sources: &mut Vec<Ref>,
    direct_nested_roots: &mut Vec<Ref>,
) -> Result<(), TotemError> {
    let inst = dom
        .get_by_ref(node_ref)
        .ok_or_else(|| TotemError::NotFound("missing instance during nested ref check".into()))?;
    scope_targets.insert(node_ref);

    if node_ref != scope_root && get_prefab_id_attr(inst, attr_name)?.is_some() {
        direct_nested_roots.push(node_ref);
        return Ok(());
    }

    scope_sources.push(node_ref);
    for &child_ref in inst.children() {
        collect_scope_nodes(
            dom,
            child_ref,
            scope_root,
            attr_name,
            scope_targets,
            scope_sources,
            direct_nested_roots,
        )?;
    }
    Ok(())
}

/// Strip `UniqueId` properties from `root_ref` and all its descendants.
pub fn strip_unique_ids(dom: &mut WeakDom, root_ref: Ref) {
    let refs: Vec<Ref> = dom
        .descendants_of(root_ref)
        .map(|inst| inst.referent())
        .collect();
    let uid_key = ustr("UniqueId");
    for r in refs {
        if let Some(inst) = dom.get_by_ref_mut(r) {
            inst.properties.remove(&uid_key);
        }
    }
}

/// Strip Rojo syncback tracking attributes (`Rojo_Id`, `Rojo_Target_*`) from `root_ref` and all its descendants.
pub fn strip_rojo_syncback_attrs(dom: &mut WeakDom, root_ref: Ref) {
    let refs: Vec<Ref> = dom
        .descendants_of(root_ref)
        .map(|inst| inst.referent())
        .collect();
    let attrs_key = ustr("Attributes");
    for r in refs {
        if let Some(inst) = dom.get_by_ref_mut(r)
            && let Some(Variant::Attributes(attrs)) = inst.properties.get_mut(&attrs_key)
        {
            let keys: Vec<String> = attrs
                .iter()
                .filter_map(|(k, _)| {
                    if k == ROJO_ID_ATTR || k.starts_with("Rojo_Target_") {
                        Some(k.clone())
                    } else {
                        None
                    }
                })
                .collect();
            for k in keys {
                attrs.remove(k.as_str());
            }
        }
    }
}

/// Check an in-memory `WeakDom` for duplicate non-nil `UniqueId`s.
pub fn find_dom_duplicate_unique_ids(dom: &WeakDom) -> Vec<DuplicateUniqueId> {
    let mut seen: HashSet<UniqueId> = HashSet::new();
    let mut duplicates = Vec::new();
    let uid_key = ustr("UniqueId");

    for inst in dom.descendants() {
        if let Some(Variant::UniqueId(uid)) = inst.properties.get(&uid_key)
            && !uid.is_nil()
            && !seen.insert(*uid)
        {
            duplicates.push(DuplicateUniqueId {
                class_name: inst.class.to_string(),
                unique_id: *uid,
                instance_path: dom.full_path_of(inst.referent(), "/"),
            });
        }
    }
    duplicates
}

/// Scan a Roblox binary `.rbxl`/`.rbxm` file directly for duplicate non-nil `UniqueId` properties
/// while safely validating chunk framing without panicking on corrupted or truncated files.
pub fn scan_binary_duplicate_unique_ids(path: &Path) -> Result<Vec<DuplicateUniqueId>, TotemError> {
    ensure_rbx_extension(path)?;
    scan_binary_file_internal(path, true)
}

fn scan_binary_file_internal(
    path: &Path,
    collect_unique_id_dups: bool,
) -> Result<Vec<DuplicateUniqueId>, TotemError> {
    let file = File::open(path).map_err(|source| TotemError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
    if file_len < 32 {
        return Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: format!("file is empty or truncated ({file_len} bytes)"),
        });
    }

    let mut reader = BufReader::new(file);
    let mut header = [0u8; 32];
    reader
        .read_exact(&mut header)
        .map_err(|e| TotemError::Deserialize {
            path: path.to_path_buf(),
            message: format!("failed reading Roblox binary header: {e}"),
        })?;
    if &header[0..8] != b"<roblox!" || &header[8..14] != b"\x89\xff\x0d\x0a\x1a\x0a" {
        return Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: "invalid Roblox binary magic header".to_string(),
        });
    }
    let version = u16::from_le_bytes([header[14], header[15]]);
    if version != 0 {
        return Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: format!("unsupported Roblox binary version {version}"),
        });
    }
    if header[24..32] != [0u8; 8] {
        return Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: "corrupted Roblox binary header reserved bytes".to_string(),
        });
    }

    let mut remaining = file_len.saturating_sub(32);
    let mut type_info: HashMap<u32, (String, usize)> = HashMap::new();
    let mut seen: HashSet<UniqueId> = HashSet::new();
    let mut duplicates = Vec::new();

    loop {
        if remaining < 16 {
            return Err(TotemError::Deserialize {
                path: path.to_path_buf(),
                message: "truncated Roblox binary file before END chunk".to_string(),
            });
        }
        let mut chunk_header = [0u8; 16];
        reader
            .read_exact(&mut chunk_header)
            .map_err(|e| TotemError::Deserialize {
                path: path.to_path_buf(),
                message: format!("truncated chunk header: {e}"),
            })?;
        remaining -= 16;

        let name = [
            chunk_header[0],
            chunk_header[1],
            chunk_header[2],
            chunk_header[3],
        ];
        let compressed_len = u32::from_le_bytes([
            chunk_header[4],
            chunk_header[5],
            chunk_header[6],
            chunk_header[7],
        ]);
        let uncompressed_len = u32::from_le_bytes([
            chunk_header[8],
            chunk_header[9],
            chunk_header[10],
            chunk_header[11],
        ]);
        let reserved = u32::from_le_bytes([
            chunk_header[12],
            chunk_header[13],
            chunk_header[14],
            chunk_header[15],
        ]);
        if reserved != 0 {
            return Err(TotemError::Deserialize {
                path: path.to_path_buf(),
                message: format!("malformed chunk reserved field ({reserved} != 0)"),
            });
        }

        let payload_len = if compressed_len == 0 {
            uncompressed_len as u64
        } else {
            compressed_len as u64
        };
        if payload_len > remaining || (uncompressed_len as usize) > MAX_BINARY_CHUNK_BYTES {
            return Err(TotemError::Deserialize {
                path: path.to_path_buf(),
                message: "corrupted chunk length exceeds bounds".to_string(),
            });
        }

        let need_data = collect_unique_id_dups && (&name == b"INST" || &name == b"PROP");
        if need_data {
            let data = if compressed_len == 0 {
                let mut buf = vec![0u8; uncompressed_len as usize];
                reader
                    .read_exact(&mut buf)
                    .map_err(|e| TotemError::Deserialize {
                        path: path.to_path_buf(),
                        message: format!("truncated uncompressed chunk: {e}"),
                    })?;
                buf
            } else {
                let mut compressed = vec![0u8; compressed_len as usize];
                reader
                    .read_exact(&mut compressed)
                    .map_err(|e| TotemError::Deserialize {
                        path: path.to_path_buf(),
                        message: format!("truncated compressed chunk: {e}"),
                    })?;
                let decompressed =
                    if compressed.len() >= 4 && compressed[0..4] == [0x28, 0xb5, 0x2f, 0xfd] {
                        zstd::bulk::decompress(&compressed, uncompressed_len as usize).map_err(
                            |e| TotemError::Deserialize {
                                path: path.to_path_buf(),
                                message: format!("zstd decompression failed: {e}"),
                            },
                        )?
                    } else {
                        lz4_flex::block::decompress(&compressed, uncompressed_len as usize)
                            .map_err(|e| TotemError::Deserialize {
                                path: path.to_path_buf(),
                                message: format!("lz4 decompression failed: {e}"),
                            })?
                    };
                if decompressed.len() != uncompressed_len as usize {
                    return Err(TotemError::Deserialize {
                        path: path.to_path_buf(),
                        message: "decompressed chunk length mismatch".to_string(),
                    });
                }
                decompressed
            };
            remaining -= payload_len;

            if &name == b"INST" {
                let mut cur = data.as_slice();
                let type_id = read_le_u32(path, &mut cur)?;
                let class_name = read_rbx_string(path, &mut cur)?;
                let _object_format = read_u8(path, &mut cur)?;
                let num_instances = read_le_u32(path, &mut cur)? as usize;
                type_info.insert(type_id, (class_name, num_instances));
            } else if &name == b"PROP" {
                let mut cur = data.as_slice();
                let type_id = read_le_u32(path, &mut cur)?;
                let prop_name = read_rbx_string(path, &mut cur)?;
                let prop_type = read_u8(path, &mut cur)?;
                if prop_name == "UniqueId"
                    && prop_type == 0x1F
                    && let Some((class_name, count)) = type_info.get(&type_id)
                {
                    let needed = count.saturating_mul(16);
                    if cur.len() >= needed {
                        for i in 0..*count {
                            let mut bytes = [0u8; 16];
                            for (b_idx, slot) in bytes.iter_mut().enumerate() {
                                *slot = cur[i + count * b_idx];
                            }
                            let index =
                                u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                            let time = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                            let random = i64::from_be_bytes([
                                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13],
                                bytes[14], bytes[15],
                            ])
                            .rotate_right(1);
                            let uid = UniqueId::new(index, time, random);
                            if !uid.is_nil() && !seen.insert(uid) {
                                duplicates.push(DuplicateUniqueId {
                                    class_name: class_name.clone(),
                                    unique_id: uid,
                                    instance_path: format!("{class_name} (UniqueId {uid})"),
                                });
                            }
                        }
                    }
                }
            }
        } else {
            // Preflight validation still verifies compressed chunks decompress cleanly
            if compressed_len == 0 {
                let copied =
                    std::io::copy(&mut (&mut reader).take(payload_len), &mut std::io::sink())
                        .map_err(|e| TotemError::Deserialize {
                            path: path.to_path_buf(),
                            message: format!("truncated chunk payload: {e}"),
                        })?;
                if copied != payload_len {
                    return Err(TotemError::Deserialize {
                        path: path.to_path_buf(),
                        message: "truncated chunk payload".to_string(),
                    });
                }
            } else {
                let mut compressed = vec![0u8; compressed_len as usize];
                reader
                    .read_exact(&mut compressed)
                    .map_err(|e| TotemError::Deserialize {
                        path: path.to_path_buf(),
                        message: format!("truncated compressed chunk: {e}"),
                    })?;
                let decompressed =
                    if compressed.len() >= 4 && compressed[0..4] == [0x28, 0xb5, 0x2f, 0xfd] {
                        zstd::bulk::decompress(&compressed, uncompressed_len as usize).map_err(
                            |e| TotemError::Deserialize {
                                path: path.to_path_buf(),
                                message: format!("zstd decompression failed: {e}"),
                            },
                        )?
                    } else {
                        lz4_flex::block::decompress(&compressed, uncompressed_len as usize)
                            .map_err(|e| TotemError::Deserialize {
                                path: path.to_path_buf(),
                                message: format!("lz4 decompression failed: {e}"),
                            })?
                    };
                if decompressed.len() != uncompressed_len as usize {
                    return Err(TotemError::Deserialize {
                        path: path.to_path_buf(),
                        message: "decompressed chunk length mismatch".to_string(),
                    });
                }
            }
            remaining -= payload_len;
        }

        if &name == b"END\0" {
            return Ok(duplicates);
        }
    }
}

fn read_u8(path: &Path, slice: &mut &[u8]) -> Result<u8, TotemError> {
    let Some((&first, rest)) = slice.split_first() else {
        return Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: "unexpected EOF reading u8 in binary chunk".to_string(),
        });
    };
    *slice = rest;
    Ok(first)
}

fn read_le_u32(path: &Path, slice: &mut &[u8]) -> Result<u32, TotemError> {
    if slice.len() < 4 {
        return Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: "unexpected EOF reading u32 in binary chunk".to_string(),
        });
    }
    let val = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
    *slice = &slice[4..];
    Ok(val)
}

fn read_rbx_string(path: &Path, slice: &mut &[u8]) -> Result<String, TotemError> {
    let len = read_le_u32(path, slice)? as usize;
    if slice.len() < len {
        return Err(TotemError::Deserialize {
            path: path.to_path_buf(),
            message: "unexpected EOF reading string in binary chunk".to_string(),
        });
    }
    let s = String::from_utf8_lossy(&slice[..len]).into_owned();
    *slice = &slice[len..];
    Ok(s)
}

/// Read an existing `String` or UTF-8 `BinaryString` attribute from `inst`
/// (without validating it as a PrefabId).
pub fn get_raw_string_attr<'a>(inst: &'a Instance, key: &str) -> Option<&'a str> {
    let attrs = get_attributes(inst)?;
    match attrs.get(key) {
        Some(Variant::String(s)) => Some(s.as_str()),
        Some(Variant::BinaryString(b)) => std::str::from_utf8(b.as_ref()).ok(),
        _ => None,
    }
}

/// Convenience helper returning `Ustr` for `"Attributes"`.
#[inline]
pub fn ustr_attrs() -> Ustr {
    ustr("Attributes")
}
