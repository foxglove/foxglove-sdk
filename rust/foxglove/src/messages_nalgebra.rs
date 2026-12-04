//! Conversions between Foxglove message types and [nalgebra] types.
//!
//! Value types (points, vectors, quaternions and poses) convert in both directions for `f32` and
//! `f64` scalars. Message fields are `f64`, so converting into an `f32` nalgebra type is lossy.
//!
//! Foxglove quaternions represent rotations, but are not required to be normalized. Conversions
//! into rotation types ([`UnitQuaternion`], [`Rotation3`], [`Isometry3`]) normalize the quaternion;
//! a zero or non-finite quaternion produces NaN components. The conversion into a raw
//! [`nalgebra::Quaternion`] preserves the components exactly.

use nalgebra::{
    Isometry3, Matrix3, Matrix3x4, Matrix6, Rotation3, SMatrix, Translation3, UnitQuaternion,
};

use crate::messages::{
    CameraCalibration, FrameTransform, Odometry, Point2, Point3, Pose, Quaternion, Vector2, Vector3,
};

macro_rules! impl_value_conversions {
    ($t:ty) => {
        #[allow(clippy::unnecessary_cast)]
        impl From<Point2> for nalgebra::Point2<$t> {
            fn from(p: Point2) -> Self {
                Self::new(p.x as $t, p.y as $t)
            }
        }

        #[allow(clippy::unnecessary_cast)]
        impl From<nalgebra::Point2<$t>> for Point2 {
            fn from(p: nalgebra::Point2<$t>) -> Self {
                Self {
                    x: p.x as f64,
                    y: p.y as f64,
                }
            }
        }

        #[allow(clippy::unnecessary_cast)]
        impl From<Point3> for nalgebra::Point3<$t> {
            fn from(p: Point3) -> Self {
                Self::new(p.x as $t, p.y as $t, p.z as $t)
            }
        }

        #[allow(clippy::unnecessary_cast)]
        impl From<nalgebra::Point3<$t>> for Point3 {
            fn from(p: nalgebra::Point3<$t>) -> Self {
                Self {
                    x: p.x as f64,
                    y: p.y as f64,
                    z: p.z as f64,
                }
            }
        }

        #[allow(clippy::unnecessary_cast)]
        impl From<Vector2> for nalgebra::Vector2<$t> {
            fn from(v: Vector2) -> Self {
                Self::new(v.x as $t, v.y as $t)
            }
        }

        #[allow(clippy::unnecessary_cast)]
        impl From<nalgebra::Vector2<$t>> for Vector2 {
            fn from(v: nalgebra::Vector2<$t>) -> Self {
                Self {
                    x: v.x as f64,
                    y: v.y as f64,
                }
            }
        }

        #[allow(clippy::unnecessary_cast)]
        impl From<Vector3> for nalgebra::Vector3<$t> {
            fn from(v: Vector3) -> Self {
                Self::new(v.x as $t, v.y as $t, v.z as $t)
            }
        }

        #[allow(clippy::unnecessary_cast)]
        impl From<nalgebra::Vector3<$t>> for Vector3 {
            fn from(v: nalgebra::Vector3<$t>) -> Self {
                Self {
                    x: v.x as f64,
                    y: v.y as f64,
                    z: v.z as f64,
                }
            }
        }

        impl From<Vector3> for Translation3<$t> {
            fn from(v: Vector3) -> Self {
                Self::from(nalgebra::Vector3::<$t>::from(v))
            }
        }

        impl From<Translation3<$t>> for Vector3 {
            fn from(t: Translation3<$t>) -> Self {
                Self::from(t.vector)
            }
        }

        /// Preserves the components exactly, without normalizing.
        #[allow(clippy::unnecessary_cast)]
        impl From<Quaternion> for nalgebra::Quaternion<$t> {
            fn from(q: Quaternion) -> Self {
                Self::new(q.w as $t, q.x as $t, q.y as $t, q.z as $t)
            }
        }

        #[allow(clippy::unnecessary_cast)]
        impl From<nalgebra::Quaternion<$t>> for Quaternion {
            fn from(q: nalgebra::Quaternion<$t>) -> Self {
                Self {
                    x: q.i as f64,
                    y: q.j as f64,
                    z: q.k as f64,
                    w: q.w as f64,
                }
            }
        }

        /// Normalizes the quaternion. A zero or non-finite quaternion produces NaN components.
        impl From<Quaternion> for UnitQuaternion<$t> {
            fn from(q: Quaternion) -> Self {
                Self::from_quaternion(nalgebra::Quaternion::<$t>::from(q))
            }
        }

        impl From<UnitQuaternion<$t>> for Quaternion {
            fn from(q: UnitQuaternion<$t>) -> Self {
                Self::from(q.into_inner())
            }
        }

        /// Normalizes the quaternion. A zero or non-finite quaternion produces NaN components.
        impl From<Quaternion> for Rotation3<$t> {
            fn from(q: Quaternion) -> Self {
                UnitQuaternion::<$t>::from(q).to_rotation_matrix()
            }
        }

        impl From<Rotation3<$t>> for Quaternion {
            fn from(r: Rotation3<$t>) -> Self {
                Self::from(UnitQuaternion::from_rotation_matrix(&r))
            }
        }

        /// A missing position is treated as the origin, and a missing orientation as the identity
        /// rotation. The orientation is normalized; a zero or non-finite quaternion produces NaN
        /// components.
        impl From<Pose> for Isometry3<$t> {
            fn from(pose: Pose) -> Self {
                isometry_from_parts(pose.position, pose.orientation)
            }
        }

        impl From<Isometry3<$t>> for Pose {
            fn from(iso: Isometry3<$t>) -> Self {
                Self {
                    position: Some(iso.translation.into()),
                    orientation: Some(iso.rotation.into()),
                }
            }
        }

        /// Converts the transform's translation and rotation, discarding the timestamp and frame
        /// IDs. Missing fields and normalization are handled as for [`Pose`].
        impl From<&FrameTransform> for Isometry3<$t> {
            fn from(tf: &FrameTransform) -> Self {
                isometry_from_parts(tf.translation, tf.rotation)
            }
        }

        /// Converts the transform's translation and rotation, discarding the timestamp and frame
        /// IDs. Missing fields and normalization are handled as for [`Pose`].
        impl From<FrameTransform> for Isometry3<$t> {
            fn from(tf: FrameTransform) -> Self {
                Self::from(&tf)
            }
        }
    };
}

impl_value_conversions!(f32);
impl_value_conversions!(f64);

fn isometry_from_parts<T>(
    translation: Option<Vector3>,
    rotation: Option<Quaternion>,
) -> Isometry3<T>
where
    T: nalgebra::RealField,
    Translation3<T>: From<Vector3>,
    UnitQuaternion<T>: From<Quaternion>,
{
    Isometry3::from_parts(
        translation.map_or_else(Translation3::identity, Translation3::from),
        rotation.map_or_else(UnitQuaternion::identity, UnitQuaternion::from),
    )
}

#[cfg_attr(docsrs, doc(cfg(feature = "nalgebra")))]
impl FrameTransform {
    /// Creates a transform from `parent_frame_id` to `child_frame_id` from an [`Isometry3`].
    ///
    /// The timestamp is left unset.
    pub fn from_isometry<T: nalgebra::Scalar>(
        parent_frame_id: impl Into<String>,
        child_frame_id: impl Into<String>,
        iso: Isometry3<T>,
    ) -> Self
    where
        Pose: From<Isometry3<T>>,
    {
        let pose = Pose::from(iso);
        Self {
            timestamp: None,
            parent_frame_id: parent_frame_id.into(),
            child_frame_id: child_frame_id.into(),
            translation: pose.position,
            rotation: pose.orientation,
        }
    }
}

/// Builds a matrix from row-major data, returning `None` if the length does not match.
fn matrix_from_row_major<const R: usize, const C: usize>(
    data: &[f64],
) -> Option<SMatrix<f64, R, C>> {
    (data.len() == R * C).then(|| SMatrix::from_row_slice(data))
}

/// Flattens a matrix into row-major data.
fn matrix_to_row_major<const R: usize, const C: usize>(m: &SMatrix<f64, R, C>) -> Vec<f64> {
    m.transpose().iter().copied().collect()
}

#[cfg_attr(docsrs, doc(cfg(feature = "nalgebra")))]
impl CameraCalibration {
    /// Returns the intrinsic camera matrix `K`, or `None` if `k` does not have 9 elements.
    pub fn k_matrix(&self) -> Option<Matrix3<f64>> {
        matrix_from_row_major(&self.k)
    }

    /// Sets the intrinsic camera matrix `K`.
    pub fn set_k_matrix(&mut self, k: &Matrix3<f64>) {
        self.k = matrix_to_row_major(k);
    }

    /// Returns the rectification matrix `R`, or `None` if `r` does not have 9 elements.
    pub fn r_matrix(&self) -> Option<Matrix3<f64>> {
        matrix_from_row_major(&self.r)
    }

    /// Sets the rectification matrix `R`.
    pub fn set_r_matrix(&mut self, r: &Matrix3<f64>) {
        self.r = matrix_to_row_major(r);
    }

    /// Returns the projection matrix `P`, or `None` if `p` does not have 12 elements.
    pub fn p_matrix(&self) -> Option<Matrix3x4<f64>> {
        matrix_from_row_major(&self.p)
    }

    /// Sets the projection matrix `P`.
    pub fn set_p_matrix(&mut self, p: &Matrix3x4<f64>) {
        self.p = matrix_to_row_major(p);
    }
}

#[cfg_attr(docsrs, doc(cfg(feature = "nalgebra")))]
impl Odometry {
    /// Returns the pose covariance matrix, or `None` if `pose_covariance` does not have 36
    /// elements.
    pub fn pose_covariance_matrix(&self) -> Option<Matrix6<f64>> {
        matrix_from_row_major(&self.pose_covariance)
    }

    /// Sets the pose covariance matrix.
    pub fn set_pose_covariance_matrix(&mut self, cov: &Matrix6<f64>) {
        self.pose_covariance = matrix_to_row_major(cov);
    }

    /// Returns the velocity covariance matrix, or `None` if `velocity_covariance` does not have
    /// 36 elements.
    pub fn velocity_covariance_matrix(&self) -> Option<Matrix6<f64>> {
        matrix_from_row_major(&self.velocity_covariance)
    }

    /// Sets the velocity covariance matrix.
    pub fn set_velocity_covariance_matrix(&mut self, cov: &Matrix6<f64>) {
        self.velocity_covariance = matrix_to_row_major(cov);
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::FRAC_1_SQRT_2;

    use nalgebra::{
        Isometry3, Matrix3, Matrix3x4, Matrix6, Rotation3, Translation3, UnitQuaternion,
    };

    use crate::messages::{
        CameraCalibration, FrameTransform, Odometry, Point2, Point3, Pose, Quaternion, Vector2,
        Vector3,
    };

    const EPSILON: f64 = 1e-12;

    #[test]
    fn test_point_and_vector_round_trip_f64() {
        let p2 = Point2 { x: 1.5, y: -2.5 };
        let na_p2 = nalgebra::Point2::<f64>::from(p2);
        assert_eq!(na_p2, nalgebra::Point2::new(1.5, -2.5));
        assert_eq!(Point2::from(na_p2), p2);

        let p3 = Point3 {
            x: 1.5,
            y: -2.5,
            z: 3.25,
        };
        let na_p3 = nalgebra::Point3::<f64>::from(p3);
        assert_eq!(na_p3, nalgebra::Point3::new(1.5, -2.5, 3.25));
        assert_eq!(Point3::from(na_p3), p3);

        let v2 = Vector2 { x: 1.5, y: -2.5 };
        let na_v2 = nalgebra::Vector2::<f64>::from(v2);
        assert_eq!(na_v2, nalgebra::Vector2::new(1.5, -2.5));
        assert_eq!(Vector2::from(na_v2), v2);

        let v3 = Vector3 {
            x: 1.5,
            y: -2.5,
            z: 3.25,
        };
        let na_v3 = nalgebra::Vector3::<f64>::from(v3);
        assert_eq!(na_v3, nalgebra::Vector3::new(1.5, -2.5, 3.25));
        assert_eq!(Vector3::from(na_v3), v3);

        let t3 = Translation3::<f64>::from(v3);
        assert_eq!(t3, Translation3::new(1.5, -2.5, 3.25));
        assert_eq!(Vector3::from(t3), v3);
    }

    #[test]
    fn test_point_and_vector_round_trip_f32() {
        let p2 = Point2 { x: 1.5, y: -2.5 };
        let na_p2 = nalgebra::Point2::<f32>::from(p2);
        assert_eq!(na_p2, nalgebra::Point2::new(1.5f32, -2.5));
        assert_eq!(Point2::from(na_p2), p2);

        let p3 = Point3 {
            x: 1.5,
            y: -2.5,
            z: 3.25,
        };
        let na_p3 = nalgebra::Point3::<f32>::from(p3);
        assert_eq!(na_p3, nalgebra::Point3::new(1.5f32, -2.5, 3.25));
        assert_eq!(Point3::from(na_p3), p3);

        let v2 = Vector2 { x: 1.5, y: -2.5 };
        let na_v2 = nalgebra::Vector2::<f32>::from(v2);
        assert_eq!(na_v2, nalgebra::Vector2::new(1.5f32, -2.5));
        assert_eq!(Vector2::from(na_v2), v2);

        let v3 = Vector3 {
            x: 1.5,
            y: -2.5,
            z: 3.25,
        };
        let na_v3 = nalgebra::Vector3::<f32>::from(v3);
        assert_eq!(na_v3, nalgebra::Vector3::new(1.5f32, -2.5, 3.25));
        assert_eq!(Vector3::from(na_v3), v3);

        let t3 = Translation3::<f32>::from(v3);
        assert_eq!(Vector3::from(t3), v3);
    }

    #[test]
    fn test_quaternion_preserves_component_order() {
        let q = Quaternion {
            x: 1.0,
            y: 2.0,
            z: 3.0,
            w: 4.0,
        };
        let na_q = nalgebra::Quaternion::<f64>::from(q);
        assert_eq!(na_q.i, 1.0);
        assert_eq!(na_q.j, 2.0);
        assert_eq!(na_q.k, 3.0);
        assert_eq!(na_q.w, 4.0);
        assert_eq!(Quaternion::from(na_q), q);

        let na_q32 = nalgebra::Quaternion::<f32>::from(q);
        assert_eq!(na_q32, nalgebra::Quaternion::new(4.0f32, 1.0, 2.0, 3.0));
        assert_eq!(Quaternion::from(na_q32), q);
    }

    #[test]
    fn test_quaternion_to_rotation_types_normalizes() {
        let q = Quaternion {
            x: 0.0,
            y: 0.0,
            z: 2.0,
            w: 2.0,
        };

        let unit = UnitQuaternion::<f64>::from(q);
        assert!((unit.norm() - 1.0).abs() < EPSILON);
        let expected = Quaternion {
            x: 0.0,
            y: 0.0,
            z: FRAC_1_SQRT_2,
            w: FRAC_1_SQRT_2,
        };
        assert_quaternion_near(Quaternion::from(unit), expected);

        let rot = Rotation3::<f64>::from(q);
        let rotated = rot * nalgebra::Vector3::x();
        assert!((rotated - nalgebra::Vector3::y()).norm() < EPSILON);
        assert_quaternion_near(Quaternion::from(rot), expected);

        let unit32 = UnitQuaternion::<f32>::from(q);
        assert!((unit32.norm() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_pose_with_missing_fields_is_identity() {
        let pose = Pose {
            position: None,
            orientation: None,
        };
        assert_eq!(Isometry3::<f64>::from(pose), Isometry3::identity());
        assert_eq!(Isometry3::<f32>::from(pose), Isometry3::identity());
    }

    #[test]
    fn test_pose_to_isometry_transforms_point() {
        // Translation (1, 2, 0) with a 90-degree rotation about z maps (1, 0, 0) to (1, 3, 0).
        let pose = Pose {
            position: Some(Vector3 {
                x: 1.0,
                y: 2.0,
                z: 0.0,
            }),
            orientation: Some(Quaternion {
                x: 0.0,
                y: 0.0,
                z: FRAC_1_SQRT_2,
                w: FRAC_1_SQRT_2,
            }),
        };
        let iso = Isometry3::<f64>::from(pose);
        let p = iso * nalgebra::Point3::new(1.0, 0.0, 0.0);
        assert!((p - nalgebra::Point3::new(1.0, 3.0, 0.0)).norm() < EPSILON);

        let round_trip = Pose::from(iso);
        assert_eq!(round_trip.position, pose.position);
        assert_quaternion_near(
            round_trip.orientation.expect("orientation"),
            pose.orientation.expect("orientation"),
        );
    }

    #[test]
    fn test_frame_transform_isometry_round_trip() {
        let iso = Isometry3::from_parts(
            Translation3::new(1.0, -2.0, 3.0),
            UnitQuaternion::from_euler_angles(0.1, 0.2, 0.3),
        );
        let tf = FrameTransform::from_isometry("world", "base_link", iso);
        assert_eq!(tf.timestamp, None);
        assert_eq!(tf.parent_frame_id, "world");
        assert_eq!(tf.child_frame_id, "base_link");
        assert_eq!(
            tf.translation,
            Some(Vector3 {
                x: 1.0,
                y: -2.0,
                z: 3.0
            })
        );

        let back = Isometry3::<f64>::from(&tf);
        assert!((back.translation.vector - iso.translation.vector).norm() < EPSILON);
        assert!(back.rotation.angle_to(&iso.rotation) < EPSILON);
        assert_eq!(Isometry3::<f64>::from(tf), back);

        let tf32 = FrameTransform::from_isometry("world", "base_link", iso.cast::<f32>());
        assert!(
            Isometry3::<f32>::from(tf32)
                .rotation
                .angle_to(&iso.rotation.cast())
                < 1e-6
        );
    }

    #[test]
    fn test_camera_calibration_matrices_are_row_major() {
        let calib = CameraCalibration {
            k: vec![500.0, 0.0, 320.0, 0.0, 510.0, 240.0, 0.0, 0.0, 1.0],
            r: vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0],
            p: vec![
                500.0, 0.0, 320.0, 10.0, 0.0, 510.0, 240.0, 20.0, 0.0, 0.0, 1.0, 0.0,
            ],
            ..Default::default()
        };

        let k = calib.k_matrix().expect("k");
        assert_eq!(k[(0, 0)], 500.0);
        assert_eq!(k[(0, 2)], 320.0);
        assert_eq!(k[(1, 1)], 510.0);
        assert_eq!(k[(1, 2)], 240.0);
        assert_eq!(k[(2, 2)], 1.0);

        let r = calib.r_matrix().expect("r");
        assert_eq!(r, Matrix3::new(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0));

        let p = calib.p_matrix().expect("p");
        assert_eq!(p[(0, 3)], 10.0);
        assert_eq!(p[(1, 3)], 20.0);
        assert_eq!(p[(2, 2)], 1.0);

        let mut out = CameraCalibration::default();
        out.set_k_matrix(&k);
        out.set_r_matrix(&r);
        out.set_p_matrix(&p);
        assert_eq!(out.k, calib.k);
        assert_eq!(out.r, calib.r);
        assert_eq!(out.p, calib.p);
    }

    #[test]
    fn test_camera_calibration_matrices_wrong_length() {
        let calib = CameraCalibration {
            k: vec![1.0; 8],
            r: vec![],
            p: vec![1.0; 9],
            ..Default::default()
        };
        assert_eq!(calib.k_matrix(), None);
        assert_eq!(calib.r_matrix(), None);
        assert_eq!(calib.p_matrix(), None::<Matrix3x4<f64>>);
    }

    #[test]
    fn test_odometry_covariance_matrices() {
        let data: Vec<f64> = (0..36).map(f64::from).collect();
        let mut odom = Odometry {
            pose_covariance: data.clone(),
            velocity_covariance: vec![0.0; 35],
            ..Default::default()
        };

        let pose_cov = odom.pose_covariance_matrix().expect("pose covariance");
        assert_eq!(pose_cov[(0, 1)], 1.0);
        assert_eq!(pose_cov[(1, 0)], 6.0);
        assert_eq!(pose_cov[(5, 5)], 35.0);
        assert_eq!(odom.velocity_covariance_matrix(), None);

        odom.set_velocity_covariance_matrix(&pose_cov);
        assert_eq!(odom.velocity_covariance, data);

        odom.set_pose_covariance_matrix(&Matrix6::identity());
        assert_eq!(odom.pose_covariance_matrix(), Some(Matrix6::identity()));
    }

    fn assert_quaternion_near(actual: Quaternion, expected: Quaternion) {
        let diff = [
            actual.x - expected.x,
            actual.y - expected.y,
            actual.z - expected.z,
            actual.w - expected.w,
        ];
        assert!(
            diff.iter().all(|d| d.abs() < EPSILON),
            "{actual:?} != {expected:?}"
        );
    }
}
