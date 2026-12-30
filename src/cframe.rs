use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};

/// Normalize `-0.0` to `0.0`.
#[inline]
pub fn clean_zero_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Normalize `-0.0` to `0.0` for `f64`.
#[inline]
pub fn clean_zero_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
pub fn clean_vec3(v: Vector3) -> Vector3 {
    Vector3::new(
        clean_zero_f32(v.x),
        clean_zero_f32(v.y),
        clean_zero_f32(v.z),
    )
}

#[inline]
pub fn dot(a: Vector3, b: Vector3) -> f64 {
    (a.x as f64) * (b.x as f64) + (a.y as f64) * (b.y as f64) + (a.z as f64) * (b.z as f64)
}

/// Multiply a row-major `Matrix3` (matching Roblox `CFrame` rotation rows `x`, `y`, `z`)
/// by a column `Vector3`.
#[inline]
pub fn mul_mat_vec(m: Matrix3, v: Vector3) -> Vector3 {
    Vector3::new(
        clean_zero_f32(dot(m.x, v) as f32),
        clean_zero_f32(dot(m.y, v) as f32),
        clean_zero_f32(dot(m.z, v) as f32),
    )
}

/// Transpose a `Matrix3`. For orthonormal SO(3) rotation matrices, transpose equals inverse.
#[inline]
pub fn transpose_mat(m: Matrix3) -> Matrix3 {
    Matrix3::new(
        Vector3::new(m.x.x, m.y.x, m.z.x),
        Vector3::new(m.x.y, m.y.y, m.z.y),
        Vector3::new(m.x.z, m.y.z, m.z.z),
    )
}

/// Multiply two `Matrix3` rotation matrices (`a * b`), where each matrix stores rows `x, y, z`.
pub fn mul_mat(a: Matrix3, b: Matrix3) -> Matrix3 {
    let bt = transpose_mat(b);
    Matrix3::new(
        Vector3::new(
            clean_zero_f32(dot(a.x, bt.x) as f32),
            clean_zero_f32(dot(a.x, bt.y) as f32),
            clean_zero_f32(dot(a.x, bt.z) as f32),
        ),
        Vector3::new(
            clean_zero_f32(dot(a.y, bt.x) as f32),
            clean_zero_f32(dot(a.y, bt.y) as f32),
            clean_zero_f32(dot(a.y, bt.z) as f32),
        ),
        Vector3::new(
            clean_zero_f32(dot(a.z, bt.x) as f32),
            clean_zero_f32(dot(a.z, bt.y) as f32),
            clean_zero_f32(dot(a.z, bt.z) as f32),
        ),
    )
}

/// Compose two `CFrame`s (`a * b`), transforming `b` by `a`.
pub fn mul_cframe(a: CFrame, b: CFrame) -> CFrame {
    let rotated = mul_mat_vec(a.orientation, b.position);
    CFrame::new(
        Vector3::new(
            clean_zero_f32((a.position.x as f64 + rotated.x as f64) as f32),
            clean_zero_f32((a.position.y as f64 + rotated.y as f64) as f32),
            clean_zero_f32((a.position.z as f64 + rotated.z as f64) as f32),
        ),
        mul_mat(a.orientation, b.orientation),
    )
}

/// Compute the rigid inverse of a `CFrame` (`R^T` and `-R^T * position`).
pub fn inverse_cframe(cf: CFrame) -> CFrame {
    let inv_rot = transpose_mat(cf.orientation);
    let rot_pos = mul_mat_vec(inv_rot, cf.position);
    CFrame::new(
        Vector3::new(
            clean_zero_f32(-rot_pos.x),
            clean_zero_f32(-rot_pos.y),
            clean_zero_f32(-rot_pos.z),
        ),
        inv_rot,
    )
}

/// Transform a 3D point by a `CFrame`.
#[inline]
pub fn transform_point(cf: CFrame, p: Vector3) -> Vector3 {
    let rp = mul_mat_vec(cf.orientation, p);
    Vector3::new(
        clean_zero_f32((cf.position.x as f64 + rp.x as f64) as f32),
        clean_zero_f32((cf.position.y as f64 + rp.y as f64) as f32),
        clean_zero_f32((cf.position.z as f64 + rp.z as f64) as f32),
    )
}

/// Construct a rotation `Matrix3` matching Roblox `CFrame.Angles(rx, ry, rz)` (`Rx * Ry * Rz`, radians).
pub fn from_euler_angles_xyz(rx: f64, ry: f64, rz: f64) -> Matrix3 {
    let (sx, cx) = rx.sin_cos();
    let (sy, cy) = ry.sin_cos();
    let (sz, cz) = rz.sin_cos();

    let rx_m = Matrix3::new(
        Vector3::new(1.0, 0.0, 0.0),
        Vector3::new(0.0, cx as f32, -sx as f32),
        Vector3::new(0.0, sx as f32, cx as f32),
    );
    let ry_m = Matrix3::new(
        Vector3::new(cy as f32, 0.0, sy as f32),
        Vector3::new(0.0, 1.0, 0.0),
        Vector3::new(-sy as f32, 0.0, cy as f32),
    );
    let rz_m = Matrix3::new(
        Vector3::new(cz as f32, -sz as f32, 0.0),
        Vector3::new(sz as f32, cz as f32, 0.0),
        Vector3::new(0.0, 0.0, 1.0),
    );
    mul_mat(rx_m, mul_mat(ry_m, rz_m))
}

/// Construct a rotation `Matrix3` matching Roblox `CFrame.fromOrientation(rx, ry, rz)` (`Ry * Rx * Rz`, radians).
pub fn from_orientation_yxz(rx: f64, ry: f64, rz: f64) -> Matrix3 {
    let (sx, cx) = rx.sin_cos();
    let (sy, cy) = ry.sin_cos();
    let (sz, cz) = rz.sin_cos();

    let rx_m = Matrix3::new(
        Vector3::new(1.0, 0.0, 0.0),
        Vector3::new(0.0, cx as f32, -sx as f32),
        Vector3::new(0.0, sx as f32, cx as f32),
    );
    let ry_m = Matrix3::new(
        Vector3::new(cy as f32, 0.0, sy as f32),
        Vector3::new(0.0, 1.0, 0.0),
        Vector3::new(-sy as f32, 0.0, cy as f32),
    );
    let rz_m = Matrix3::new(
        Vector3::new(cz as f32, -sz as f32, 0.0),
        Vector3::new(sz as f32, cz as f32, 0.0),
        Vector3::new(0.0, 0.0, 1.0),
    );
    mul_mat(ry_m, mul_mat(rx_m, rz_m))
}

/// Extract `[rx, ry, rz]` orientation angles in degrees matching Roblox `CFrame:ToOrientation()` (`YXZ`).
pub fn to_orientation_deg(m: Matrix3) -> [f32; 3] {
    let r12 = -(m.y.z as f64);
    let clamped = r12.clamp(-1.0, 1.0);
    let rx = clamped.asin();

    let (ry, rz) = if r12.abs() < 0.999_999 {
        let ry = (m.x.z as f64).atan2(m.z.z as f64);
        let rz = (m.y.x as f64).atan2(m.y.y as f64);
        (ry, rz)
    } else {
        let ry = (-(m.z.x as f64)).atan2(m.x.x as f64);
        (ry, 0.0)
    };

    [
        clean_zero_f32(rx.to_degrees() as f32),
        clean_zero_f32(ry.to_degrees() as f32),
        clean_zero_f32(rz.to_degrees() as f32),
    ]
}

/// Compute `det(R)` for a `Matrix3`.
pub fn determinant(m: Matrix3) -> f64 {
    let a = m.x.x as f64;
    let b = m.x.y as f64;
    let c = m.x.z as f64;
    let d = m.y.x as f64;
    let e = m.y.y as f64;
    let f = m.y.z as f64;
    let g = m.z.x as f64;
    let h = m.z.y as f64;
    let i = m.z.z as f64;
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

pub fn approx_eq_vec3(a: Vector3, b: Vector3, eps: f32) -> bool {
    (a.x - b.x).abs() <= eps && (a.y - b.y).abs() <= eps && (a.z - b.z).abs() <= eps
}

pub fn approx_eq_mat3(a: Matrix3, b: Matrix3, eps: f32) -> bool {
    approx_eq_vec3(a.x, b.x, eps) && approx_eq_vec3(a.y, b.y, eps) && approx_eq_vec3(a.z, b.z, eps)
}

pub fn approx_eq_cframe(a: CFrame, b: CFrame, eps: f32) -> bool {
    approx_eq_vec3(a.position, b.position, eps) && approx_eq_mat3(a.orientation, b.orientation, eps)
}
