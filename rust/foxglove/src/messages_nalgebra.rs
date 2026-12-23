//! Conversions between Foxglove message types and [nalgebra] types.
//!
//! Each supported nalgebra version has its own cargo feature and dependency name (for example
//! `nalgebra-0_34`, imported as `nalgebra_0_34`), and [`impl_nalgebra_conversions`] is invoked
//! once per version. Types from different nalgebra versions are distinct, so the impls do not
//! overlap.
//!
//! Conversions into nalgebra types copy fields exactly. They produce `f64` types only, because
//! message fields are `f64`, and they never normalize quaternions: nalgebra itself only offers
//! normalization through explicitly named constructors such as `UnitQuaternion::from_quaternion`
//! and `UnitQuaternion::try_new`, which callers can apply to the converted `Quaternion`.
//!
//! Conversions from nalgebra types accept `f32` and `f64`, both of which widen to `f64` exactly.
//!
//! [nalgebra]: https://docs.rs/nalgebra

use crate::messages::{Point2, Point3, Pose, Quaternion, Vector2, Vector3};

/// Implements conversions from nalgebra types with scalar `$t` into Foxglove message types.
macro_rules! impl_from_nalgebra {
    ($na:ident, $t:ty) => {
        impl From<$na::Point2<$t>> for Point2 {
            fn from(p: $na::Point2<$t>) -> Self {
                Self {
                    x: f64::from(p.x),
                    y: f64::from(p.y),
                }
            }
        }

        impl From<$na::Point3<$t>> for Point3 {
            fn from(p: $na::Point3<$t>) -> Self {
                Self {
                    x: f64::from(p.x),
                    y: f64::from(p.y),
                    z: f64::from(p.z),
                }
            }
        }

        impl From<$na::Vector2<$t>> for Vector2 {
            fn from(v: $na::Vector2<$t>) -> Self {
                Self {
                    x: f64::from(v.x),
                    y: f64::from(v.y),
                }
            }
        }

        impl From<$na::Vector3<$t>> for Vector3 {
            fn from(v: $na::Vector3<$t>) -> Self {
                Self {
                    x: f64::from(v.x),
                    y: f64::from(v.y),
                    z: f64::from(v.z),
                }
            }
        }

        impl From<$na::Translation3<$t>> for Vector3 {
            fn from(t: $na::Translation3<$t>) -> Self {
                Self::from(t.vector)
            }
        }

        impl From<$na::Quaternion<$t>> for Quaternion {
            fn from(q: $na::Quaternion<$t>) -> Self {
                Self {
                    x: f64::from(q.i),
                    y: f64::from(q.j),
                    z: f64::from(q.k),
                    w: f64::from(q.w),
                }
            }
        }

        impl From<$na::UnitQuaternion<$t>> for Quaternion {
            fn from(q: $na::UnitQuaternion<$t>) -> Self {
                Self::from(q.into_inner())
            }
        }

        impl From<$na::Rotation3<$t>> for Quaternion {
            fn from(r: $na::Rotation3<$t>) -> Self {
                Self::from($na::UnitQuaternion::from_rotation_matrix(&r))
            }
        }

        impl From<$na::Isometry3<$t>> for Pose {
            fn from(iso: $na::Isometry3<$t>) -> Self {
                Self {
                    position: Some(iso.translation.into()),
                    orientation: Some(iso.rotation.into()),
                }
            }
        }
    };
}

/// Implements all conversions between Foxglove message types and the nalgebra crate `$na`.
macro_rules! impl_nalgebra_conversions {
    ($na:ident) => {
        impl From<Point2> for $na::Point2<f64> {
            fn from(p: Point2) -> Self {
                Self::new(p.x, p.y)
            }
        }

        impl From<Point3> for $na::Point3<f64> {
            fn from(p: Point3) -> Self {
                Self::new(p.x, p.y, p.z)
            }
        }

        impl From<Vector2> for $na::Vector2<f64> {
            fn from(v: Vector2) -> Self {
                Self::new(v.x, v.y)
            }
        }

        impl From<Vector3> for $na::Vector3<f64> {
            fn from(v: Vector3) -> Self {
                Self::new(v.x, v.y, v.z)
            }
        }

        impl From<Vector3> for $na::Translation3<f64> {
            fn from(v: Vector3) -> Self {
                Self::new(v.x, v.y, v.z)
            }
        }

        /// Copies the components without normalizing.
        impl From<Quaternion> for $na::Quaternion<f64> {
            fn from(q: Quaternion) -> Self {
                Self::new(q.w, q.x, q.y, q.z)
            }
        }

        impl_from_nalgebra!($na, f32);
        impl_from_nalgebra!($na, f64);
    };
}

#[cfg(feature = "nalgebra-0_34")]
impl_nalgebra_conversions!(nalgebra_0_34);

#[cfg(all(test, feature = "nalgebra-0_34"))]
mod tests {
    use std::f64::consts::FRAC_1_SQRT_2;

    use nalgebra_0_34 as na;

    use crate::messages::{Point2, Point3, Pose, Quaternion, Vector2, Vector3};

    const EPSILON: f64 = 1e-12;

    #[test]
    fn test_point_and_vector_round_trip() {
        let p2 = Point2 { x: 1.5, y: -2.5 };
        let na_p2 = na::Point2::from(p2);
        assert_eq!(na_p2, na::Point2::new(1.5, -2.5));
        assert_eq!(Point2::from(na_p2), p2);

        let p3 = Point3 {
            x: 1.5,
            y: -2.5,
            z: 3.25,
        };
        let na_p3 = na::Point3::from(p3);
        assert_eq!(na_p3, na::Point3::new(1.5, -2.5, 3.25));
        assert_eq!(Point3::from(na_p3), p3);

        let v2 = Vector2 { x: 1.5, y: -2.5 };
        let na_v2 = na::Vector2::from(v2);
        assert_eq!(na_v2, na::Vector2::new(1.5, -2.5));
        assert_eq!(Vector2::from(na_v2), v2);

        let v3 = Vector3 {
            x: 1.5,
            y: -2.5,
            z: 3.25,
        };
        let na_v3 = na::Vector3::from(v3);
        assert_eq!(na_v3, na::Vector3::new(1.5, -2.5, 3.25));
        assert_eq!(Vector3::from(na_v3), v3);

        let t3 = na::Translation3::from(v3);
        assert_eq!(t3, na::Translation3::new(1.5, -2.5, 3.25));
        assert_eq!(Vector3::from(t3), v3);
    }

    #[test]
    fn test_f32_nalgebra_types_widen_exactly() {
        assert_eq!(
            Point2::from(na::Point2::new(1.5f32, -2.5)),
            Point2 { x: 1.5, y: -2.5 }
        );
        assert_eq!(
            Point3::from(na::Point3::new(1.5f32, -2.5, 3.25)),
            Point3 {
                x: 1.5,
                y: -2.5,
                z: 3.25
            }
        );
        assert_eq!(
            Vector2::from(na::Vector2::new(1.5f32, -2.5)),
            Vector2 { x: 1.5, y: -2.5 }
        );
        let v3 = Vector3 {
            x: 1.5,
            y: -2.5,
            z: 3.25,
        };
        assert_eq!(Vector3::from(na::Vector3::new(1.5f32, -2.5, 3.25)), v3);
        assert_eq!(Vector3::from(na::Translation3::new(1.5f32, -2.5, 3.25)), v3);
        assert_eq!(
            Quaternion::from(na::Quaternion::new(4.0f32, 1.0, 2.0, 3.0)),
            Quaternion {
                x: 1.0,
                y: 2.0,
                z: 3.0,
                w: 4.0
            }
        );
    }

    #[test]
    fn test_quaternion_preserves_component_order() {
        let q = Quaternion {
            x: 1.0,
            y: 2.0,
            z: 3.0,
            w: 4.0,
        };
        let na_q = na::Quaternion::from(q);
        assert_eq!(na_q.i, 1.0);
        assert_eq!(na_q.j, 2.0);
        assert_eq!(na_q.k, 3.0);
        assert_eq!(na_q.w, 4.0);
        assert_eq!(Quaternion::from(na_q), q);
    }

    #[test]
    fn test_quaternion_conversion_does_not_normalize() {
        let q = Quaternion {
            x: 0.0,
            y: 0.0,
            z: 2.0,
            w: 2.0,
        };
        let na_q = na::Quaternion::from(q);
        assert_eq!(na_q, na::Quaternion::new(2.0, 0.0, 0.0, 2.0));

        let unit = na::UnitQuaternion::from_quaternion(na_q);
        let expected = Quaternion {
            x: 0.0,
            y: 0.0,
            z: FRAC_1_SQRT_2,
            w: FRAC_1_SQRT_2,
        };
        assert_quaternion_near(Quaternion::from(unit), expected);
    }

    #[test]
    fn test_rotation_types_to_quaternion() {
        let unit = na::UnitQuaternion::from_euler_angles(0.1, 0.2, 0.3);
        let expected = Quaternion::from(unit);
        assert_quaternion_near(Quaternion::from(unit.to_rotation_matrix()), expected);

        let unit32 = unit.cast::<f32>();
        let q32 = Quaternion::from(unit32);
        assert_eq!(q32.w, f64::from(unit32.w));
        assert_eq!(q32.x, f64::from(unit32.i));
    }

    #[test]
    fn test_isometry_to_pose() {
        // Translation (1, 2, 0) with a 90-degree rotation about z.
        let iso = na::Isometry3::from_parts(
            na::Translation3::new(1.0, 2.0, 0.0),
            na::UnitQuaternion::from_axis_angle(
                &na::Vector3::z_axis(),
                std::f64::consts::FRAC_PI_2,
            ),
        );
        let pose = Pose::from(iso);
        assert_eq!(
            pose.position,
            Some(Vector3 {
                x: 1.0,
                y: 2.0,
                z: 0.0
            })
        );
        assert_quaternion_near(
            pose.orientation.expect("orientation"),
            Quaternion {
                x: 0.0,
                y: 0.0,
                z: FRAC_1_SQRT_2,
                w: FRAC_1_SQRT_2,
            },
        );

        let pose32 = Pose::from(iso.cast::<f32>());
        assert!(pose32.position.is_some());
        assert!(pose32.orientation.is_some());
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
