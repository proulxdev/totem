use std::collections::{BTreeMap, BTreeSet, HashMap};

use blake3::Hasher;
use rbx_dom_weak::{Instance, WeakDom, ustr};
use rbx_reflection::{DataType, ReflectionDatabase};
use rbx_types::{
    Attributes, BinaryString, CFrame, Color3, Color3uint8, ContentType, Matrix3,
    PhysicalProperties, Ref, Variant, VariantType, Vector2, Vector3,
};

use crate::cframe::{clean_zero_f32, inverse_cframe, mul_cframe};
use crate::dom::{
    ROJO_TARGET_PRIMARY_PART_ATTR, TOTEM_CHILD_HASH_ATTR, get_attributes, get_cframe,
    get_prefab_id_attr, get_tags, get_world_pivot_data, is_base_part, resolve_model_pivot,
    sorted_dedup_tags,
};
use crate::error::TotemError;

const QUANTIZE_SCALE: f64 = 1000.0;
pub const TOTEM_CHILD_HASH_PREFIX: &str = "v1:";
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Format a 256-bit BLAKE3 digest as a Studio Play-safe `TotemChildHash` attribute value.
///
/// Roblox Studio's NextGenReplicator strips string attributes longer than 50 characters on
/// Edit-to-Play copy (such as bare 64-char hex). Standard Base64 with a `"v1:"` prefix keeps
/// the lossless 256-bit digest at 47 characters.
pub fn encode_child_hash(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(TOTEM_CHILD_HASH_PREFIX.len() + 44);
    out.push_str(TOTEM_CHILD_HASH_PREFIX);

    for chunk in digest.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(BASE64_ALPHABET[(triple >> 18) & 0x3f] as char);
        out.push(BASE64_ALPHABET[(triple >> 12) & 0x3f] as char);
        out.push(if chunk.len() > 1 {
            BASE64_ALPHABET[(triple >> 6) & 0x3f] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64_ALPHABET[triple & 0x3f] as char
        } else {
            '='
        });
    }

    out
}

#[inline]
fn quantize_f64(v: f64) -> Option<i64> {
    if !v.is_finite() {
        return None;
    }
    let q = (v * QUANTIZE_SCALE).round() as i64;
    Some(if q == 0 { 0 } else { q })
}

#[inline]
fn hash_bytes(h: &mut Hasher, bytes: &[u8]) {
    h.update(&(bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

#[inline]
fn hash_str(h: &mut Hasher, s: &str) {
    hash_bytes(h, s.as_bytes());
}

#[inline]
fn hash_f64(h: &mut Hasher, v: f64) {
    if let Some(q) = quantize_f64(v) {
        h.update(&[0]);
        h.update(&q.to_le_bytes());
    } else if v.is_nan() {
        h.update(&[1]);
    } else if v.is_sign_positive() {
        h.update(&[2]);
    } else {
        h.update(&[3]);
    }
}

#[inline]
fn hash_f32(h: &mut Hasher, v: f32) {
    hash_f64(h, v as f64);
}

fn hash_vec2(h: &mut Hasher, v: Vector2) {
    hash_f32(h, v.x);
    hash_f32(h, v.y);
}

fn hash_vec3(h: &mut Hasher, v: Vector3) {
    hash_f32(h, v.x);
    hash_f32(h, v.y);
    hash_f32(h, v.z);
}

fn hash_mat3(h: &mut Hasher, m: Matrix3) {
    hash_vec3(h, m.x);
    hash_vec3(h, m.y);
    hash_vec3(h, m.z);
}

fn hash_cframe(h: &mut Hasher, cf: CFrame) {
    hash_vec3(h, cf.position);
    hash_mat3(h, cf.orientation);
}

fn hash_color3(h: &mut Hasher, c: Color3) {
    hash_f32(h, c.r);
    hash_f32(h, c.g);
    hash_f32(h, c.b);
}

fn quantized_vec3_key(v: Vector3) -> [i64; 3] {
    [
        quantize_f64(v.x as f64).unwrap_or(i64::MAX),
        quantize_f64(v.y as f64).unwrap_or(i64::MAX),
        quantize_f64(v.z as f64).unwrap_or(i64::MAX),
    ]
}

/// Sort children of `parent_ref` deterministically by `(ClassName, Name, quantized_relative_pos)`.
fn sorted_children_with_keys(
    dom: &WeakDom,
    parent_ref: Ref,
    inv_pivot: CFrame,
) -> Result<Vec<Ref>, TotemError> {
    let parent = dom
        .get_by_ref(parent_ref)
        .ok_or_else(|| TotemError::NotFound("missing parent ref during hash".to_string()))?;

    let mut entries: Vec<(Ref, &str, &str, [i64; 3])> = Vec::with_capacity(parent.children().len());
    for &child_ref in parent.children() {
        let child = dom
            .get_by_ref(child_ref)
            .ok_or_else(|| TotemError::NotFound("missing child ref during hash".to_string()))?;

        let qpos = if child.class == "Model" {
            let child_pivot = resolve_model_pivot(dom, child_ref);
            let rel = mul_cframe(inv_pivot, child_pivot);
            quantized_vec3_key(rel.position)
        } else if is_base_part(child.class.as_str()) {
            let cf = get_cframe(child).unwrap_or_else(CFrame::identity);
            let rel = mul_cframe(inv_pivot, cf);
            quantized_vec3_key(rel.position)
        } else if matches!(child.class.as_str(), "Attachment" | "Bone") {
            let cf = get_cframe(child).unwrap_or_else(CFrame::identity);
            quantized_vec3_key(cf.position)
        } else {
            [0, 0, 0]
        };

        entries.push((child_ref, child.class.as_str(), child.name.as_str(), qpos));
    }

    entries.sort_by(|a, b| (a.1, a.2, a.3).cmp(&(b.1, b.2, b.3)));
    Ok(entries.into_iter().map(|(r, _, _, _)| r).collect())
}

fn assign_traversal_indices(
    dom: &WeakDom,
    node_ref: Ref,
    root_ref: Ref,
    inv_pivot: CFrame,
    attr_name: &str,
    indices: &mut HashMap<Ref, usize>,
) -> Result<(), TotemError> {
    let next_idx = indices.len();
    indices.insert(node_ref, next_idx);

    if node_ref != root_ref
        && let Some(inst) = dom.get_by_ref(node_ref)
        && get_prefab_id_attr(inst, attr_name)?.is_some()
    {
        return Ok(());
    }

    for child_ref in sorted_children_with_keys(dom, node_ref, inv_pivot)? {
        assign_traversal_indices(dom, child_ref, root_ref, inv_pivot, attr_name, indices)?;
    }
    Ok(())
}

fn hash_ref_target(h: &mut Hasher, target: Ref, indices: &HashMap<Ref, usize>) {
    if target.is_none() {
        h.update(&[0]);
    } else if let Some(&idx) = indices.get(&target) {
        h.update(&[1]);
        h.update(&(idx as u64).to_le_bytes());
    } else {
        h.update(&[2]);
    }
}

fn hash_attributes(
    h: &mut Hasher,
    attrs: &Attributes,
    exclude_keys: &[&str],
    indices: &HashMap<Ref, usize>,
) {
    let filtered: Vec<(&String, &Variant)> = attrs
        .iter()
        .filter(|(k, _)| !exclude_keys.contains(&k.as_str()))
        .collect();
    h.update(&(filtered.len() as u64).to_le_bytes());
    for (k, v) in filtered {
        hash_str(h, k);
        match v {
            Variant::String(s) => {
                hash_str(h, "AttrStringBytes");
                hash_bytes(h, s.as_bytes());
            }
            Variant::BinaryString(b) => {
                hash_str(h, "AttrStringBytes");
                hash_bytes(h, b.as_ref());
            }
            other => hash_variant(h, other, indices),
        }
    }
}

fn hash_variant(h: &mut Hasher, val: &Variant, indices: &HashMap<Ref, usize>) {
    match val {
        Variant::Axes(v) => {
            hash_str(h, "Axes");
            h.update(&[v.bits()]);
        }
        Variant::BinaryString(v) => {
            hash_str(h, "BinaryString");
            hash_bytes(h, v.as_ref());
        }
        Variant::Bool(v) => {
            hash_str(h, "Bool");
            h.update(&[*v as u8]);
        }
        Variant::BrickColor(v) => {
            hash_str(h, "BrickColor");
            h.update(&(*v as u16).to_le_bytes());
        }
        Variant::CFrame(v) => {
            hash_str(h, "CFrame");
            hash_cframe(h, *v);
        }
        Variant::Color3(v) => {
            hash_str(h, "Color3");
            hash_color3(h, *v);
        }
        Variant::Color3uint8(v) => {
            hash_str(h, "Color3uint8");
            h.update(&[v.r, v.g, v.b]);
        }
        Variant::ColorSequence(v) => {
            hash_str(h, "ColorSequence");
            h.update(&(v.keypoints.len() as u64).to_le_bytes());
            for kp in &v.keypoints {
                hash_f32(h, kp.time);
                hash_color3(h, kp.color);
            }
        }
        Variant::ContentId(v) => {
            hash_str(h, "ContentId");
            hash_str(h, v.as_str());
        }
        Variant::Content(v) => {
            hash_str(h, "Content");
            match v.value() {
                ContentType::None => {
                    h.update(&[0]);
                }
                ContentType::Uri(uri) => {
                    h.update(&[1]);
                    hash_str(h, uri);
                }
                ContentType::Object(r) => {
                    h.update(&[2]);
                    hash_ref_target(h, *r, indices);
                }
                _ => {
                    h.update(&[255]);
                }
            }
        }
        Variant::Enum(v) => {
            hash_str(h, "Enum");
            h.update(&v.to_u32().to_le_bytes());
        }
        Variant::EnumItem(v) => {
            hash_str(h, "EnumItem");
            hash_str(h, &v.ty);
            h.update(&v.value.to_le_bytes());
        }
        Variant::Faces(v) => {
            hash_str(h, "Faces");
            h.update(&[v.bits()]);
        }
        Variant::Float32(v) => {
            hash_str(h, "Float32");
            hash_f32(h, *v);
        }
        Variant::Float64(v) => {
            hash_str(h, "Float64");
            hash_f64(h, *v);
        }
        Variant::Int32(v) => {
            hash_str(h, "Int32");
            h.update(&v.to_le_bytes());
        }
        Variant::Int64(v) => {
            hash_str(h, "Int64");
            h.update(&v.to_le_bytes());
        }
        Variant::NumberRange(v) => {
            hash_str(h, "NumberRange");
            hash_f32(h, v.min);
            hash_f32(h, v.max);
        }
        Variant::NumberSequence(v) => {
            hash_str(h, "NumberSequence");
            h.update(&(v.keypoints.len() as u64).to_le_bytes());
            for kp in &v.keypoints {
                hash_f32(h, kp.time);
                hash_f32(h, kp.value);
                hash_f32(h, kp.envelope);
            }
        }
        Variant::PhysicalProperties(v) => {
            hash_str(h, "PhysicalProperties");
            match v {
                PhysicalProperties::Default => {
                    h.update(&[0]);
                }
                PhysicalProperties::Custom(c) => {
                    h.update(&[1]);
                    hash_f32(h, c.density());
                    hash_f32(h, c.friction());
                    hash_f32(h, c.elasticity());
                    hash_f32(h, c.friction_weight());
                    hash_f32(h, c.elasticity_weight());
                    hash_f32(h, c.acoustic_absorption());
                }
            }
        }
        Variant::Ray(v) => {
            hash_str(h, "Ray");
            hash_vec3(h, v.origin);
            hash_vec3(h, v.direction);
        }
        Variant::Rect(v) => {
            hash_str(h, "Rect");
            hash_vec2(h, v.min);
            hash_vec2(h, v.max);
        }
        Variant::Ref(r) => {
            hash_str(h, "Ref");
            hash_ref_target(h, *r, indices);
        }
        Variant::Region3(v) => {
            hash_str(h, "Region3");
            hash_vec3(h, v.min);
            hash_vec3(h, v.max);
        }
        Variant::Region3int16(v) => {
            hash_str(h, "Region3int16");
            h.update(&v.min.x.to_le_bytes());
            h.update(&v.min.y.to_le_bytes());
            h.update(&v.min.z.to_le_bytes());
            h.update(&v.max.x.to_le_bytes());
            h.update(&v.max.y.to_le_bytes());
            h.update(&v.max.z.to_le_bytes());
        }
        Variant::SharedString(v) => {
            hash_str(h, "SharedString");
            hash_bytes(h, v.data());
        }
        Variant::String(v) => {
            hash_str(h, "String");
            hash_str(h, v);
        }
        Variant::UDim(v) => {
            hash_str(h, "UDim");
            hash_f32(h, v.scale);
            h.update(&v.offset.to_le_bytes());
        }
        Variant::UDim2(v) => {
            hash_str(h, "UDim2");
            hash_f32(h, v.x.scale);
            h.update(&v.x.offset.to_le_bytes());
            hash_f32(h, v.y.scale);
            h.update(&v.y.offset.to_le_bytes());
        }
        Variant::Vector2(v) => {
            hash_str(h, "Vector2");
            hash_vec2(h, *v);
        }
        Variant::Vector2int16(v) => {
            hash_str(h, "Vector2int16");
            h.update(&v.x.to_le_bytes());
            h.update(&v.y.to_le_bytes());
        }
        Variant::Vector3(v) => {
            hash_str(h, "Vector3");
            hash_vec3(h, *v);
        }
        Variant::Vector3int16(v) => {
            hash_str(h, "Vector3int16");
            h.update(&v.x.to_le_bytes());
            h.update(&v.y.to_le_bytes());
            h.update(&v.z.to_le_bytes());
        }
        Variant::OptionalCFrame(v) => {
            hash_str(h, "OptionalCFrame");
            match v {
                None => {
                    h.update(&[0]);
                }
                Some(cf) => {
                    h.update(&[1]);
                    hash_cframe(h, *cf);
                }
            }
        }
        Variant::Tags(tags) => {
            hash_str(h, "Tags");
            let sorted: BTreeSet<&str> = tags.iter().collect();
            h.update(&(sorted.len() as u64).to_le_bytes());
            for t in sorted {
                hash_str(h, t);
            }
        }
        Variant::Attributes(attrs) => {
            hash_str(h, "Attributes");
            hash_attributes(h, attrs, &[], indices);
        }
        Variant::Font(font) => {
            hash_str(h, "Font");
            hash_str(h, &font.family);
            h.update(&font.weight.as_u16().to_le_bytes());
            h.update(&[font.style.as_u8()]);
            match &font.cached_face_id {
                None => {
                    h.update(&[0]);
                }
                Some(id) => {
                    h.update(&[1]);
                    hash_str(h, id);
                }
            }
        }
        Variant::UniqueId(uid) => {
            hash_str(h, "UniqueId");
            h.update(&uid.index().to_le_bytes());
            h.update(&uid.time().to_le_bytes());
            h.update(&uid.random().to_le_bytes());
        }
        Variant::MaterialColors(mc) => {
            hash_str(h, "MaterialColors");
            hash_bytes(h, &mc.encode());
        }
        Variant::SecurityCapabilities(sc) => {
            hash_str(h, "SecurityCapabilities");
            h.update(&sc.bits().to_le_bytes());
        }
        Variant::NetAssetRef(nar) => {
            hash_str(h, "NetAssetRef");
            hash_bytes(h, nar.data());
        }
        Variant::AssetContentMap(acm) => {
            hash_str(h, "AssetContentMap");
            match acm.bundle_asset_id() {
                None => {
                    h.update(&[0]);
                }
                Some(id) => {
                    h.update(&[1]);
                    h.update(&id.to_le_bytes());
                }
            }
            h.update(&(acm.len() as u64).to_le_bytes());
            for (k, v) in acm.iter() {
                hash_str(h, k);
                hash_bytes(h, v.as_ref());
            }
        }
        other => {
            hash_str(h, "Unknown");
            hash_str(h, &format!("{other:?}"));
        }
    }
}

fn hash_child_node(
    h: &mut Hasher,
    dom: &WeakDom,
    node_ref: Ref,
    inv_pivot: CFrame,
    attr_name: &str,
    indices: &HashMap<Ref, usize>,
) -> Result<(), TotemError> {
    let inst = dom
        .get_by_ref(node_ref)
        .ok_or_else(|| TotemError::NotFound("missing descendant ref".to_string()))?;
    let is_nested_prefab = get_prefab_id_attr(inst, attr_name)?.is_some();

    if is_nested_prefab {
        h.update(b"NESTED_NODE");
        hash_str(h, inst.class.as_str());
        hash_str(h, &inst.name);

        let rel_pivot = mul_cframe(inv_pivot, resolve_model_pivot(dom, node_ref));
        h.update(&[3]);
        hash_cframe(h, rel_pivot);

        let normalized_props = non_default_properties(inst, true);
        h.update(&(normalized_props.len() as u64).to_le_bytes());
        for (key, val) in &normalized_props {
            hash_str(h, key);
            if *key == "Attributes"
                && let Variant::Attributes(attrs) = val
            {
                hash_str(h, "Attributes");
                hash_attributes(h, attrs, &[TOTEM_CHILD_HASH_ATTR], indices);
            } else {
                hash_variant(h, val, indices);
            }
        }
        return Ok(());
    }

    h.update(b"NODE");
    hash_str(h, inst.class.as_str());
    hash_str(h, &inst.name);

    let base_part = is_base_part(inst.class.as_str());
    if base_part {
        let cf = get_cframe(inst).unwrap_or_else(CFrame::identity);
        let rel_cf = mul_cframe(inv_pivot, cf);
        h.update(&[1]);
        hash_cframe(h, rel_cf);
    } else if inst.class == "Model" {
        if let Some(wp) = get_world_pivot_data(inst) {
            let rel_wp = mul_cframe(inv_pivot, wp);
            h.update(&[2]);
            hash_cframe(h, rel_wp);
        } else {
            h.update(&[0]);
        }
    } else {
        h.update(&[0]);
    }

    let normalized_props = non_default_properties(inst, false);
    h.update(&(normalized_props.len() as u64).to_le_bytes());
    for (key, val) in &normalized_props {
        hash_str(h, key);
        hash_variant(h, val, indices);
    }

    let children = sorted_children_with_keys(dom, node_ref, inv_pivot)?;
    h.update(&(children.len() as u64).to_le_bytes());
    for child_ref in children {
        hash_child_node(h, dom, child_ref, inv_pivot, attr_name, indices)?;
    }

    Ok(())
}

fn non_default_properties(inst: &Instance, is_nested_prefab: bool) -> BTreeMap<&str, Variant> {
    let base_part = is_base_part(inst.class.as_str());
    let props = collect_sorted_hashable_properties(inst, base_part, is_nested_prefab);
    let mut out = BTreeMap::new();
    for (key, val) in props {
        if !is_default_property_value(inst.class.as_str(), key, val) {
            out.insert(key, val.clone());
        }
    }
    out
}

fn is_default_property_value(class_name: &str, prop_name: &str, val: &Variant) -> bool {
    if let Ok(db) = rbx_reflection_database::get()
        && let Some(class_desc) = db.classes.get(class_name)
    {
        if let Some(default_val) = db.find_default_property(class_desc, prop_name) {
            return quantized_variant_eq(val, default_val);
        }
        if let Some(prop_ty) = find_property_type(db, class_desc, prop_name)
            && is_fallback_default(prop_ty, val)
        {
            return true;
        }
    }
    is_fallback_default(val.ty(), val)
}

fn find_property_type(
    db: &ReflectionDatabase<'_>,
    class_desc: &rbx_reflection::ClassDescriptor<'_>,
    prop_name: &str,
) -> Option<VariantType> {
    for cls in db.superclasses_iter(class_desc) {
        if let Some(prop) = cls.properties.get(prop_name) {
            return Some(match &prop.data_type {
                DataType::Value(vt) => *vt,
                DataType::Enum(_) => VariantType::Enum,
                _ => prop.data_type.ty(),
            });
        }
    }
    None
}

fn is_fallback_default(ty: VariantType, val: &Variant) -> bool {
    match (ty, val) {
        (VariantType::Bool, Variant::Bool(b)) => !*b,
        (VariantType::Int32, Variant::Int32(v)) => *v == 0,
        (VariantType::Int64, Variant::Int64(v)) => *v == 0,
        (VariantType::Float32, Variant::Float32(v)) => quantize_f64(*v as f64) == Some(0),
        (VariantType::Float64, Variant::Float64(v)) => quantize_f64(*v) == Some(0),
        (VariantType::String, Variant::String(s)) => s.is_empty(),
        (VariantType::BinaryString, Variant::BinaryString(b)) => {
            <BinaryString as AsRef<[u8]>>::as_ref(b).is_empty()
        }
        (VariantType::Vector2, Variant::Vector2(v)) => {
            quantized_vec2_eq(*v, Vector2::new(0.0, 0.0))
        }
        (VariantType::Vector3, Variant::Vector3(v)) => quantized_vec3_key(*v) == [0, 0, 0],
        (VariantType::CFrame, Variant::CFrame(cf)) => quantized_cframe_eq(*cf, CFrame::identity()),
        (VariantType::OptionalCFrame, Variant::OptionalCFrame(None)) => true,
        (VariantType::Ref, Variant::Ref(r)) => r.is_none(),
        (VariantType::Content, Variant::Content(c)) => matches!(c.value(), ContentType::None),
        (VariantType::Tags, Variant::Tags(t)) => t.is_empty(),
        (VariantType::Attributes, Variant::Attributes(a)) => a.is_empty(),
        (VariantType::Color3, Variant::Color3(c)) => {
            quantized_color3_eq(*c, Color3::new(0.0, 0.0, 0.0))
        }
        (VariantType::Color3uint8, Variant::Color3uint8(c)) => *c == Color3uint8::new(0, 0, 0),
        (
            VariantType::PhysicalProperties,
            Variant::PhysicalProperties(PhysicalProperties::Default),
        ) => true,
        _ => false,
    }
}

fn quantized_vec2_eq(a: Vector2, b: Vector2) -> bool {
    quantize_f64(a.x as f64) == quantize_f64(b.x as f64)
        && quantize_f64(a.y as f64) == quantize_f64(b.y as f64)
}

fn quantized_color3_eq(a: Color3, b: Color3) -> bool {
    quantize_f64(a.r as f64) == quantize_f64(b.r as f64)
        && quantize_f64(a.g as f64) == quantize_f64(b.g as f64)
        && quantize_f64(a.b as f64) == quantize_f64(b.b as f64)
}

fn quantized_cframe_eq(a: CFrame, b: CFrame) -> bool {
    quantized_vec3_key(a.position) == quantized_vec3_key(b.position)
        && quantized_vec3_key(a.orientation.x) == quantized_vec3_key(b.orientation.x)
        && quantized_vec3_key(a.orientation.y) == quantized_vec3_key(b.orientation.y)
        && quantized_vec3_key(a.orientation.z) == quantized_vec3_key(b.orientation.z)
}

pub(crate) fn quantized_variant_eq(a: &Variant, b: &Variant) -> bool {
    match (a, b) {
        (Variant::Float32(x), Variant::Float32(y)) => {
            quantize_f64(*x as f64) == quantize_f64(*y as f64)
        }
        (Variant::Float64(x), Variant::Float64(y)) => quantize_f64(*x) == quantize_f64(*y),
        (Variant::Vector2(x), Variant::Vector2(y)) => quantized_vec2_eq(*x, *y),
        (Variant::Vector3(x), Variant::Vector3(y)) => {
            quantized_vec3_key(*x) == quantized_vec3_key(*y)
        }
        (Variant::CFrame(x), Variant::CFrame(y)) => quantized_cframe_eq(*x, *y),
        (Variant::OptionalCFrame(Some(x)), Variant::OptionalCFrame(Some(y))) => {
            quantized_cframe_eq(*x, *y)
        }
        (Variant::OptionalCFrame(None), Variant::OptionalCFrame(None)) => true,
        (Variant::Color3(x), Variant::Color3(y)) => quantized_color3_eq(*x, *y),
        (Variant::Tags(x), Variant::Tags(y)) => x.is_empty() && y.is_empty() || x == y,
        (Variant::Attributes(x), Variant::Attributes(y)) => x.is_empty() && y.is_empty() || x == y,
        (Variant::BinaryString(x), Variant::String(y)) => {
            <BinaryString as AsRef<[u8]>>::as_ref(x) == y.as_bytes()
        }
        (Variant::String(x), Variant::BinaryString(y)) => {
            x.as_bytes() == <BinaryString as AsRef<[u8]>>::as_ref(y)
        }
        _ => a == b,
    }
}

fn collect_sorted_hashable_properties<'a>(
    inst: &'a Instance,
    base_part: bool,
    is_nested_prefab: bool,
) -> BTreeMap<&'a str, &'a Variant> {
    let mut map: BTreeMap<&'a str, &'a Variant> = BTreeMap::new();
    let has_canonical_size = inst.properties.contains_key(&ustr("Size"));

    for (k, v) in &inst.properties {
        let key = k.as_str();
        if matches!(key, "UniqueId" | "HistoryId" | "SourceAssetId") {
            continue;
        }
        if base_part && key == "CFrame" {
            continue;
        }
        if inst.class == "Model" && matches!(key, "WorldPivotData" | "NeedsPivotMigration") {
            continue;
        }
        if is_nested_prefab && key == "PrimaryPart" {
            continue;
        }
        if base_part && key == "size" {
            if !has_canonical_size {
                map.insert("Size", v);
            }
            continue;
        }
        map.insert(key, v);
    }
    map
}

/// Compute the pivot-relative BLAKE3 child hash (`TotemChildHash`) for the `Model` at `model_ref`.
pub fn compute_child_hash(dom: &WeakDom, model_ref: Ref) -> Result<String, TotemError> {
    compute_child_hash_with_attr(dom, model_ref, "PrefabId")
}

/// Compute the pivot-relative BLAKE3 child hash (`TotemChildHash`) for the `Model` at `model_ref`,
/// stopping at nested prefab boundaries marked by `attr_name`.
pub fn compute_child_hash_with_attr(
    dom: &WeakDom,
    model_ref: Ref,
    attr_name: &str,
) -> Result<String, TotemError> {
    let model = dom.get_by_ref(model_ref).ok_or_else(|| {
        TotemError::NotFound("missing model ref while computing child hash".to_string())
    })?;
    let model_pivot = resolve_model_pivot(dom, model_ref);
    let inv_pivot = inverse_cframe(model_pivot);

    let mut indices = HashMap::new();
    assign_traversal_indices(
        dom,
        model_ref,
        model_ref,
        inv_pivot,
        attr_name,
        &mut indices,
    )?;

    let mut hasher = Hasher::new();
    hasher.update(b"TOTEM_CHILD_HASH_V1");

    match model.properties.get(&ustr("PrimaryPart")) {
        Some(Variant::Ref(target)) => hash_ref_target(&mut hasher, *target, &indices),
        _ => hash_ref_target(&mut hasher, Ref::none(), &indices),
    }

    let children = sorted_children_with_keys(dom, model_ref, inv_pivot)?;
    hasher.update(&(children.len() as u64).to_le_bytes());
    for child_ref in children {
        hash_child_node(&mut hasher, dom, child_ref, inv_pivot, attr_name, &indices)?;
    }

    let hash = hasher.finalize();
    Ok(encode_child_hash(hash.as_bytes()))
}

/// Produce concise, actionable diff descriptions comparing a placed model's child
/// subtree against its canonical prefab's child subtree.
pub fn diff_model_against_canonical(
    placed_dom: &WeakDom,
    placed_ref: Ref,
    canon_dom: &WeakDom,
    canon_ref: Ref,
) -> Result<Vec<String>, TotemError> {
    diff_model_against_canonical_with_attr(placed_dom, placed_ref, canon_dom, canon_ref, "PrefabId")
}

/// Produce concise, actionable diff descriptions comparing a placed model's child
/// subtree against its canonical prefab's child subtree, respecting nested `attr_name` boundaries.
pub fn diff_model_against_canonical_with_attr(
    placed_dom: &WeakDom,
    placed_ref: Ref,
    canon_dom: &WeakDom,
    canon_ref: Ref,
    attr_name: &str,
) -> Result<Vec<String>, TotemError> {
    let placed_inv = inverse_cframe(resolve_model_pivot(placed_dom, placed_ref));
    let canon_inv = inverse_cframe(resolve_model_pivot(canon_dom, canon_ref));

    let mut placed_paths = HashMap::new();
    collect_rel_paths(placed_dom, placed_ref, "", &mut placed_paths);
    let mut canon_paths = HashMap::new();
    collect_rel_paths(canon_dom, canon_ref, "", &mut canon_paths);

    let mut deltas = Vec::new();

    // Check root PrimaryPart target change
    if let (Some(p_root), Some(c_root)) = (
        placed_dom.get_by_ref(placed_ref),
        canon_dom.get_by_ref(canon_ref),
    ) {
        let p_pp = ref_label(p_root.properties.get(&ustr("PrimaryPart")), &placed_paths);
        let c_pp = ref_label(c_root.properties.get(&ustr("PrimaryPart")), &canon_paths);
        if p_pp != c_pp {
            deltas.push(format!("PrimaryPart: {c_pp} -> {p_pp}"));
        }
    }

    diff_children_recursive(
        placed_dom,
        placed_ref,
        placed_inv,
        &placed_paths,
        canon_dom,
        canon_ref,
        canon_inv,
        &canon_paths,
        attr_name,
        "",
        &mut deltas,
    )?;

    const MAX_DIFF_LINES: usize = 12;
    if deltas.len() > MAX_DIFF_LINES {
        let extra = deltas.len() - MAX_DIFF_LINES;
        deltas.truncate(MAX_DIFF_LINES);
        deltas.push(format!("... and {extra} more difference(s)"));
    }

    Ok(deltas)
}

fn collect_rel_paths(dom: &WeakDom, node_ref: Ref, prefix: &str, out: &mut HashMap<Ref, String>) {
    out.insert(
        node_ref,
        if prefix.is_empty() {
            "<root>".to_string()
        } else {
            prefix.to_string()
        },
    );
    let Some(inst) = dom.get_by_ref(node_ref) else {
        return;
    };
    for &child_ref in inst.children() {
        if let Some(child) = dom.get_by_ref(child_ref) {
            let child_path = if prefix.is_empty() {
                child.name.clone()
            } else {
                format!("{prefix}/{}", child.name)
            };
            collect_rel_paths(dom, child_ref, &child_path, out);
        }
    }
}

fn ref_label(val: Option<&Variant>, paths: &HashMap<Ref, String>) -> String {
    match val {
        None => "none".to_string(),
        Some(Variant::Ref(r)) if r.is_none() => "none".to_string(),
        Some(Variant::Ref(r)) => paths
            .get(r)
            .cloned()
            .unwrap_or_else(|| "<external>".to_string()),
        _ => "none".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_children_recursive(
    placed_dom: &WeakDom,
    placed_parent: Ref,
    placed_inv: CFrame,
    placed_paths: &HashMap<Ref, String>,
    canon_dom: &WeakDom,
    canon_parent: Ref,
    canon_inv: CFrame,
    canon_paths: &HashMap<Ref, String>,
    attr_name: &str,
    rel_prefix: &str,
    deltas: &mut Vec<String>,
) -> Result<(), TotemError> {
    let p_children = grouped_children(placed_dom, placed_parent, placed_inv)?;
    let c_children = grouped_children(canon_dom, canon_parent, canon_inv)?;

    let mut all_keys: BTreeSet<(&str, &str)> = BTreeSet::new();
    all_keys.extend(p_children.keys().copied());
    all_keys.extend(c_children.keys().copied());

    for key @ (class_name, name) in all_keys {
        let child_rel = if rel_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{rel_prefix}/{name}")
        };

        let p_list = p_children.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let c_list = c_children.get(&key).map(Vec::as_slice).unwrap_or(&[]);

        let pair_count = p_list.len().min(c_list.len());
        for idx in 0..pair_count {
            let p_entry = &p_list[idx];
            let c_entry = &c_list[idx];
            diff_matched_node(
                placed_dom,
                p_entry.node_ref,
                placed_inv,
                placed_paths,
                canon_dom,
                c_entry.node_ref,
                canon_inv,
                canon_paths,
                attr_name,
                &child_rel,
                deltas,
            )?;
        }

        for extra in &p_list[pair_count..] {
            let _ = extra;
            deltas.push(format!("added {class_name} '{child_rel}'"));
        }
        for missing in &c_list[pair_count..] {
            let _ = missing;
            deltas.push(format!("removed {class_name} '{child_rel}'"));
        }
    }

    Ok(())
}

struct GroupedChild {
    node_ref: Ref,
    rel_pos: [i64; 3],
}

fn grouped_children<'a>(
    dom: &'a WeakDom,
    parent_ref: Ref,
    inv_pivot: CFrame,
) -> Result<BTreeMap<(&'a str, &'a str), Vec<GroupedChild>>, TotemError> {
    let parent = dom
        .get_by_ref(parent_ref)
        .ok_or_else(|| TotemError::NotFound("missing parent ref during diff".to_string()))?;
    let mut map: BTreeMap<(&'a str, &'a str), Vec<GroupedChild>> = BTreeMap::new();

    for &child_ref in parent.children() {
        let child = dom
            .get_by_ref(child_ref)
            .ok_or_else(|| TotemError::NotFound("missing child ref during diff".to_string()))?;
        let rel_pos = if child.class == "Model" {
            let p = resolve_model_pivot(dom, child_ref);
            quantized_vec3_key(mul_cframe(inv_pivot, p).position)
        } else if is_base_part(child.class.as_str()) {
            let cf = get_cframe(child).unwrap_or_else(CFrame::identity);
            quantized_vec3_key(mul_cframe(inv_pivot, cf).position)
        } else if matches!(child.class.as_str(), "Attachment" | "Bone") {
            let cf = get_cframe(child).unwrap_or_else(CFrame::identity);
            quantized_vec3_key(cf.position)
        } else {
            [0, 0, 0]
        };

        map.entry((child.class.as_str(), child.name.as_str()))
            .or_default()
            .push(GroupedChild {
                node_ref: child_ref,
                rel_pos,
            });
    }

    for list in map.values_mut() {
        list.sort_by_key(|c| c.rel_pos);
    }
    Ok(map)
}

#[allow(clippy::too_many_arguments)]
fn diff_matched_node(
    placed_dom: &WeakDom,
    placed_ref: Ref,
    placed_inv: CFrame,
    placed_paths: &HashMap<Ref, String>,
    canon_dom: &WeakDom,
    canon_ref: Ref,
    canon_inv: CFrame,
    canon_paths: &HashMap<Ref, String>,
    attr_name: &str,
    rel_path: &str,
    deltas: &mut Vec<String>,
) -> Result<(), TotemError> {
    let p_inst = placed_dom
        .get_by_ref(placed_ref)
        .ok_or_else(|| TotemError::NotFound("missing placed node in diff".to_string()))?;
    let c_inst = canon_dom
        .get_by_ref(canon_ref)
        .ok_or_else(|| TotemError::NotFound("missing canonical node in diff".to_string()))?;

    let p_is_nested = get_prefab_id_attr(p_inst, attr_name)?.is_some();
    let c_is_nested = get_prefab_id_attr(c_inst, attr_name)?.is_some();
    let nested_boundary = p_is_nested || c_is_nested;

    if nested_boundary {
        let c_rel = mul_cframe(canon_inv, resolve_model_pivot(canon_dom, canon_ref));
        let p_rel = mul_cframe(placed_inv, resolve_model_pivot(placed_dom, placed_ref));
        if quantized_vec3_key(c_rel.position) != quantized_vec3_key(p_rel.position) {
            let dx = p_rel.position.x - c_rel.position.x;
            let dy = p_rel.position.y - c_rel.position.y;
            let dz = p_rel.position.z - c_rel.position.z;
            deltas.push(format!(
                "{rel_path}.Pivot: moved relative offset by ({}, {}, {})",
                fmt_f32(dx),
                fmt_f32(dy),
                fmt_f32(dz)
            ));
        } else if !quantized_cframe_eq(c_rel, p_rel) {
            deltas.push(format!("{rel_path}.Pivot: rotated relative orientation"));
        }
    } else if is_base_part(c_inst.class.as_str()) {
        let c_rel = mul_cframe(
            canon_inv,
            get_cframe(c_inst).unwrap_or_else(CFrame::identity),
        );
        let p_rel = mul_cframe(
            placed_inv,
            get_cframe(p_inst).unwrap_or_else(CFrame::identity),
        );
        if quantized_vec3_key(c_rel.position) != quantized_vec3_key(p_rel.position) {
            let dx = p_rel.position.x - c_rel.position.x;
            let dy = p_rel.position.y - c_rel.position.y;
            let dz = p_rel.position.z - c_rel.position.z;
            deltas.push(format!(
                "{rel_path}.CFrame: moved relative offset by ({}, {}, {})",
                fmt_f32(dx),
                fmt_f32(dy),
                fmt_f32(dz)
            ));
        } else if !quantized_cframe_eq(c_rel, p_rel) {
            deltas.push(format!("{rel_path}.CFrame: rotated relative orientation"));
        }
    } else if c_inst.class == "Model" {
        let c_wp = get_world_pivot_data(c_inst).map(|w| mul_cframe(canon_inv, w));
        let p_wp = get_world_pivot_data(p_inst).map(|w| mul_cframe(placed_inv, w));
        if match (c_wp, p_wp) {
            (None, None) => false,
            (Some(a), Some(b)) => !quantized_cframe_eq(a, b),
            _ => true,
        } {
            deltas.push(format!("{rel_path}.WorldPivotData: changed"));
        }
    }

    let c_props = non_default_properties(c_inst, nested_boundary);
    let p_props = non_default_properties(p_inst, nested_boundary);
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    keys.extend(c_props.keys().copied());
    keys.extend(p_props.keys().copied());

    let attr_excludes: &[&str] = if nested_boundary {
        &[TOTEM_CHILD_HASH_ATTR]
    } else {
        &[]
    };

    for k in keys {
        match (c_props.get(k), p_props.get(k)) {
            (Some(Variant::Attributes(_)), _) | (_, Some(Variant::Attributes(_))) => {
                diff_attrs_only(c_inst, p_inst, attr_excludes, rel_path, deltas);
            }
            (Some(Variant::Tags(_)), _) | (_, Some(Variant::Tags(_))) => {
                diff_tags_only(c_inst, p_inst, rel_path, deltas);
            }
            (Some(Variant::Ref(cr)), Some(Variant::Ref(pr))) => {
                let cs = ref_label(Some(&Variant::Ref(*cr)), canon_paths);
                let ps = ref_label(Some(&Variant::Ref(*pr)), placed_paths);
                if cs != ps {
                    deltas.push(format!("{rel_path}.{k}: {cs} -> {ps}"));
                }
            }
            (Some(cv), Some(pv)) => {
                if !quantized_variant_eq(cv, pv) {
                    deltas.push(format!(
                        "{rel_path}.{k}: {} -> {}",
                        fmt_variant(cv),
                        fmt_variant(pv)
                    ));
                }
            }
            (Some(cv), None) => {
                deltas.push(format!("{rel_path}.{k}: {} -> <default>", fmt_variant(cv)));
            }
            (None, Some(pv)) => {
                deltas.push(format!("{rel_path}.{k}: <default> -> {}", fmt_variant(pv)));
            }
            (None, None) => {}
        }
    }

    if nested_boundary {
        return Ok(());
    }

    diff_children_recursive(
        placed_dom,
        placed_ref,
        placed_inv,
        placed_paths,
        canon_dom,
        canon_ref,
        canon_inv,
        canon_paths,
        attr_name,
        rel_path,
        deltas,
    )
}

fn diff_tags_only(c_inst: &Instance, p_inst: &Instance, rel_path: &str, deltas: &mut Vec<String>) {
    let c_tags: BTreeSet<&str> = get_tags(c_inst)
        .map(|t| t.iter().collect())
        .unwrap_or_default();
    let p_tags: BTreeSet<&str> = get_tags(p_inst)
        .map(|t| t.iter().collect())
        .unwrap_or_default();
    if c_tags != p_tags {
        let c_vec: Vec<&str> = c_tags.into_iter().collect();
        let p_vec: Vec<&str> = p_tags.into_iter().collect();
        deltas.push(format!("{rel_path}.Tags: {c_vec:?} -> {p_vec:?}"));
    }
}

fn diff_attrs_only(
    c_inst: &Instance,
    p_inst: &Instance,
    exclude_keys: &[&str],
    rel_path: &str,
    deltas: &mut Vec<String>,
) {
    let c_attrs = get_attributes(c_inst);
    let p_attrs = get_attributes(p_inst);
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    if let Some(ca) = c_attrs {
        keys.extend(
            ca.iter()
                .map(|(k, _)| k.as_str())
                .filter(|k| !exclude_keys.contains(k)),
        );
    }
    if let Some(pa) = p_attrs {
        keys.extend(
            pa.iter()
                .map(|(k, _)| k.as_str())
                .filter(|k| !exclude_keys.contains(k)),
        );
    }
    for k in keys {
        let cv = c_attrs.and_then(|a| a.get(k));
        let pv = p_attrs.and_then(|a| a.get(k));
        match (cv, pv) {
            (Some(a), Some(b)) if !quantized_variant_eq(a, b) => {
                deltas.push(format!(
                    "{rel_path}.Attributes.{k}: {} -> {}",
                    fmt_variant(a),
                    fmt_variant(b)
                ));
            }
            (Some(a), None) => {
                deltas.push(format!(
                    "{rel_path}.Attributes.{k}: {} -> <removed>",
                    fmt_variant(a)
                ));
            }
            (None, Some(b)) => {
                deltas.push(format!(
                    "{rel_path}.Attributes.{k}: <unset> -> {}",
                    fmt_variant(b)
                ));
            }
            _ => {}
        }
    }
}

fn fmt_f32(v: f32) -> String {
    let clean = clean_zero_f32(v);
    let rounded = (clean as f64 * 1000.0).round() / 1000.0;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{}", rounded.round() as i64)
    } else {
        format!("{rounded}")
    }
}

fn fmt_vec3(v: Vector3) -> String {
    format!("({}, {}, {})", fmt_f32(v.x), fmt_f32(v.y), fmt_f32(v.z))
}

fn fmt_variant(v: &Variant) -> String {
    match v {
        Variant::Vector3(vec) => fmt_vec3(*vec),
        Variant::Float32(f) => fmt_f32(*f),
        Variant::Float64(f) => fmt_f32(*f as f32),
        Variant::Int32(i) => i.to_string(),
        Variant::Int64(i) => i.to_string(),
        Variant::Bool(b) => b.to_string(),
        Variant::String(s) => format!("\"{s}\""),
        Variant::BinaryString(b) => match std::str::from_utf8(b.as_ref()) {
            Ok(s) => format!("\"{s}\""),
            Err(_) => format!("<{} bytes>", <BinaryString as AsRef<[u8]>>::as_ref(b).len()),
        },
        Variant::Color3(c) => format!(
            "Color3({}, {}, {})",
            fmt_f32(c.r),
            fmt_f32(c.g),
            fmt_f32(c.b)
        ),
        Variant::Color3uint8(c) => format!("Color3uint8({}, {}, {})", c.r, c.g, c.b),
        Variant::CFrame(cf) => format!("CFrame(pos={})", fmt_vec3(cf.position)),
        other => format!("{other:?}"),
    }
}

/// Strip inherited canonical root properties, attributes, and tags from a collapsed placement
/// `Model`, preserving per-placement overrides and `attr_name`.
pub(crate) fn strip_canonical_model_defaults(
    dom: &mut WeakDom,
    model_ref: Ref,
    prefab_id: &str,
    canon_root: Option<&Instance>,
    attr_name: &str,
    strip_metadata_props: bool,
) {
    let canon_attrs = canon_root
        .and_then(get_attributes)
        .cloned()
        .unwrap_or_default();
    let canon_tags: BTreeSet<String> = canon_root
        .and_then(get_tags)
        .map(|t| t.iter().map(str::to_owned).collect())
        .unwrap_or_default();

    let Some(model) = dom.get_by_ref_mut(model_ref) else {
        return;
    };

    if let Some(canon_inst) = canon_root {
        let props_to_remove: Vec<_> = model
            .properties
            .iter()
            .filter_map(|(&prop_name, val)| {
                let key = prop_name.as_str();
                if strip_metadata_props && matches!(key, "UniqueId" | "HistoryId" | "SourceAssetId")
                {
                    return Some(prop_name);
                }
                if matches!(
                    key,
                    "Attributes"
                        | "Tags"
                        | "PrimaryPart"
                        | "WorldPivotData"
                        | "NeedsPivotMigration"
                        | "UniqueId"
                        | "HistoryId"
                        | "SourceAssetId"
                ) {
                    return None;
                }
                if let Some(canon_val) = canon_inst.properties.get(&prop_name)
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
    } else if strip_metadata_props {
        for key in ["UniqueId", "HistoryId", "SourceAssetId"] {
            model.properties.remove(&ustr(key));
        }
    }

    if let Some(Variant::Attributes(attrs)) = model.properties.get_mut(&ustr("Attributes")) {
        attrs.remove(TOTEM_CHILD_HASH_ATTR);
        if canon_root.is_some() {
            let keys_to_remove: Vec<String> = attrs
                .iter()
                .filter_map(|(k, v)| {
                    if k == attr_name
                        || (!strip_metadata_props && k == ROJO_TARGET_PRIMARY_PART_ATTR)
                    {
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
        }
        attrs.insert(
            attr_name.to_string(),
            Variant::String(prefab_id.to_string()),
        );
    }

    if let Some(tags) = get_tags(model).cloned() {
        let override_tags: Vec<String> = if canon_root.is_some() {
            tags.iter()
                .filter(|t| !canon_tags.contains(*t))
                .map(str::to_owned)
                .collect()
        } else {
            tags.iter().map(str::to_owned).collect()
        };
        if override_tags.is_empty() {
            model.properties.remove(&ustr("Tags"));
        } else {
            let sorted = sorted_dedup_tags(&rbx_types::Tags::from(override_tags));
            model.properties.insert(ustr("Tags"), Variant::Tags(sorted));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    fn is_bare_64_hex(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
    }

    #[test]
    fn encode_child_hash_uses_v1_base64_within_studio_limit() {
        assert_eq!(
            encode_child_hash(&[0u8; 32]),
            "v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        );
        assert_eq!(
            encode_child_hash(&[0xffu8; 32]),
            "v1://////////////////////////////////////////8="
        );
        let seq: [u8; 32] = std::array::from_fn(|i| i as u8);
        assert_eq!(
            encode_child_hash(&seq),
            "v1:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="
        );

        let encoded = encode_child_hash(&seq);
        assert!(encoded.starts_with(TOTEM_CHILD_HASH_PREFIX));
        assert_eq!(encoded.len(), 47);
        assert!(encoded.len() <= 50);
        assert!(!is_bare_64_hex(&encoded));
    }

    #[test]
    fn compute_child_hash_returns_v1_base64_and_is_pivot_invariant() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let model = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("Model")
                .with_name("BoxModel")
                .with_property(
                    "WorldPivotData",
                    Variant::OptionalCFrame(Some(CFrame::identity())),
                ),
        );
        let part = dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Body")
                .with_property("Size", Vector3::new(2.0, 4.0, 6.0))
                .with_property(
                    "CFrame",
                    CFrame::new(Vector3::new(1.0, 2.0, 3.0), Matrix3::identity()),
                ),
        );

        let h1 = compute_child_hash(&dom, model).expect("compute child hash");
        assert!(h1.starts_with(TOTEM_CHILD_HASH_PREFIX));
        assert_eq!(h1.len(), 47);
        assert!(h1.len() <= 50);
        assert!(!is_bare_64_hex(&h1));

        // Translating model pivot and child together preserves pivot-relative hash
        let shift = Vector3::new(25.0, -10.0, 40.0);
        dom.get_by_ref_mut(model).unwrap().properties.insert(
            ustr("WorldPivotData"),
            Variant::OptionalCFrame(Some(CFrame::new(shift, Matrix3::identity()))),
        );
        dom.get_by_ref_mut(part).unwrap().properties.insert(
            ustr("CFrame"),
            Variant::CFrame(CFrame::new(
                Vector3::new(1.0 + shift.x, 2.0 + shift.y, 3.0 + shift.z),
                Matrix3::identity(),
            )),
        );
        let h2 = compute_child_hash(&dom, model).expect("recompute shifted child hash");
        assert_eq!(h1, h2);

        // Editing a child property changes the hash while preserving format
        dom.get_by_ref_mut(part)
            .unwrap()
            .properties
            .insert(ustr("Size"), Variant::Vector3(Vector3::new(3.0, 4.0, 6.0)));
        let h3 = compute_child_hash(&dom, model).expect("recompute edited child hash");
        assert_ne!(h1, h3);
        assert!(h3.starts_with(TOTEM_CHILD_HASH_PREFIX));
        assert_eq!(h3.len(), 47);
        assert!(!is_bare_64_hex(&h3));
    }
}
