use super::*;
use bevy::reflect::Typed;

#[derive(Debug, Clone, bevy::reflect::Reflect, PartialEq)]
#[reflect(Default)]
struct Pose {
    translation: Vec3,
    rotation: Quat,
    scale: Vec3,
    tint: Color,
    label: String,
    speed: f32,
    count: u32,
}

impl Default for Pose {
    fn default() -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            tint: Color::BLACK,
            label: String::new(),
            speed: 0.0,
            count: 0,
        }
    }
}

fn registry() -> TypeRegistry {
    let mut registry = TypeRegistry::new();
    registry.register::<Pose>();
    registry
}

fn apply(registry: &TypeRegistry, json: &Value) -> Result<Pose, EngineError> {
    let codec = Codec::new(registry);
    let mut value = Pose::default();
    codec.apply(&mut value, json, "Pose", &[])?;
    Ok(value)
}

#[test]
fn partial_objects_keep_defaults_and_accept_shorthands() {
    let registry = registry();
    let pose = apply(
        &registry,
        &json!({
            "translation": [1, 2, 3],
            "scale": { "y": 2.0 },
            "rotation": { "euler_deg": [90, 0, 0] },
            "tint": "#ff8000",
            "speed": 1,
            "count": 7.0,
        }),
    )
    .unwrap();
    assert_eq!(pose.translation, Vec3::new(1.0, 2.0, 3.0));
    assert_eq!(pose.scale, Vec3::new(1.0, 2.0, 1.0));
    assert_eq!(pose.tint, Color::srgb(1.0, 128.0 / 255.0, 0.0));
    assert!(
        (pose.rotation.w - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5,
        "{:?}",
        pose.rotation
    );
    assert_eq!(pose.speed, 1.0);
    assert_eq!(pose.count, 7);
    assert_eq!(pose.label, "");
}

#[test]
fn round_trips_through_the_json_form() {
    let registry = registry();
    let pose = Pose {
        translation: Vec3::new(0.1, 0.2, 0.3),
        speed: 0.1,
        tint: Color::srgb(1.0, 0.0, 0.0),
        ..Pose::default()
    };
    let codec = Codec::new(&registry);
    let out = codec.to_json(&World::new(), &pose, "Pose").unwrap();
    assert_eq!(out["translation"], json!([0.1, 0.2, 0.3]));
    assert_eq!(out["speed"], json!(0.1));
    assert_eq!(
        out["rotation"],
        json!({ "x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0 })
    );
    assert_eq!(out["tint"], json!([1.0, 0.0, 0.0, 1.0]));
    assert_eq!(out["scale"], json!([1.0, 1.0, 1.0]));
    let restored = apply(&registry, &out).unwrap();
    assert_eq!(restored, pose);
}

#[test]
fn typos_come_back_with_suggestions() {
    let registry = registry();
    let err = apply(&registry, &json!({ "transation": [0, 0, 0] })).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    assert!(err.hint.unwrap().contains("translation"));
    assert_eq!(err.details["fields"][0], "translation");
}

#[test]
fn type_errors_point_at_the_field() {
    let registry = registry();
    let err = apply(&registry, &json!({ "translation": [1, "x", 3] })).unwrap_err();
    assert!(err.message.contains("number"), "{err}");
    let err = apply(&registry, &json!({ "count": 1.5 })).unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidParams);
    let err = apply(&registry, &json!({ "speed": null })).unwrap_err();
    assert!(err.message.contains("null"), "{err}");
}

#[derive(Debug, Clone, PartialEq, bevy::reflect::Reflect)]
struct NoRegisteredDefault {
    position: Vec2,
    tag: String,
}

#[test]
fn types_without_reflect_default_are_assembled_from_field_defaults() {
    let mut registry = TypeRegistry::new();
    registry.register::<NoRegisteredDefault>();
    let codec = Codec::new(&registry);
    let info = <NoRegisteredDefault as Typed>::type_info();
    let value = codec
        .new_value(
            &World::new(),
            info,
            &json!({ "tag": "hero" }),
            "NoRegisteredDefault",
        )
        .unwrap();
    let value = value.take::<NoRegisteredDefault>().unwrap();
    assert_eq!(
        value,
        NoRegisteredDefault {
            position: Vec2::ZERO,
            tag: "hero".to_string()
        }
    );
}

#[test]
fn describe_shows_defaults_and_accepts() {
    let registry = registry();
    let doc = Codec::new(&registry)
        .describe(<Pose as Typed>::type_info())
        .unwrap();
    assert_eq!(doc["name"], "Pose");
    assert_eq!(doc["default"]["scale"], json!([1.0, 1.0, 1.0]));
    let fields = doc["fields"].as_array().unwrap();
    let rotation = fields.iter().find(|f| f["name"] == "rotation").unwrap();
    assert!(rotation["accepts"].as_str().unwrap().contains("euler_deg"));
}
