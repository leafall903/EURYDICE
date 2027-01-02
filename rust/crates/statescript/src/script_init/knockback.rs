//! Evaluate radial and override-vector combat impulses independently of health loss.
//!
//! Floor/ring/deflection/landing-point semantics aligned with OpenWatch
//! `internal/game/combat/knock.go` (`knockRecord`, `shotKnockOf`, `deflectedBy`,
//! `ringAt`, `finish`; LicenseRef-OpenWatch-Snapshot-1.0) while retaining
//! EURYDICE's `Knockback` type and generic STU schema decoding.

use serde_json::Value as Json;

use crate::{
    script_expr::{self, EvalError, authored_number},
    script_graph::Node,
    script_wire::Value,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Knockback {
    horizontal: f32,
    upward: f32,
    min_up: Option<f32>,
    override_vec: Option<[f32; 3]>,
    turns_on_deflect: bool,
    of_shot: bool,
    rings: Vec<(f32, [f32; 2])>,
}

impl Knockback {
    pub fn from_authored(
        modify_health: &Json,
        evaluate: &mut impl FnMut(&Json) -> Result<Value, EvalError>,
    ) -> Option<Self> {
        Self::from_authored_with_parent(modify_health, None, evaluate)
    }

    /// Decode a volley projectile's knockback record and detect whether its
    /// source centre references the volley's `m_out_ProjectileID` output
    /// variable (so impact uses the projectile landing point).
    pub fn from_authored_for_shot(
        volley_node: &Node,
        modify_health: &Json,
        evaluate: &mut impl FnMut(&Json) -> Result<Value, EvalError>,
    ) -> Option<Self> {
        let mut kb = Self::from_authored(modify_health, evaluate)?;
        kb.of_shot = is_shot_centre(volley_node, modify_health);
        Some(kb)
    }

    pub fn from_authored_with_parent(
        modify_health: &Json,
        parent: Option<&Json>,
        evaluate: &mut impl FnMut(&Json) -> Result<Value, EvalError>,
    ) -> Option<Self> {
        let base_horizontal = authored_number(
            modify_health.get(crate::schema::fields::KNOCKBACK_BASE_HORIZONTAL),
            0.0,
            evaluate,
        )
        .ok()? as f32;
        let radial_horizontal = modify_health
            .get(crate::schema::fields::VM_FIELD_792F0B4D)
            .filter(|v| !v.is_null())
            .or_else(|| {
                parent
                    .and_then(|p| p.get(crate::schema::fields::VM_FIELD_792F0B4D))
                    .filter(|v| !v.is_null())
            })
            .and_then(|v| authored_number(Some(v), 0.0, evaluate).ok())
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v != 0.0);
        let horizontal = if base_horizontal == 0.0 {
            radial_horizontal.unwrap_or(0.0)
        } else {
            base_horizontal
        };
        let upward = authored_number(
            modify_health.get(crate::schema::fields::KNOCKBACK_UPWARD),
            0.0,
            evaluate,
        )
        .ok()? as f32;
        // `m_knockbackMinVerticalImpulse` (`KNOCKBACK_UPWARD_FLOOR`) is a floor applied
        // inside rings with positive lift scalar, NOT an additive or replacement lift.
        let min_up = modify_health
            .get(crate::schema::fields::KNOCKBACK_UPWARD_FLOOR)
            .filter(|v| !v.is_null())
            .and_then(|v| authored_number(Some(v), 0.0, evaluate).ok())
            .map(|v| v as f32)
            .filter(|v| v.is_finite());
        let override_vec = modify_health
            .get(crate::schema::fields::EFFECT_FIELD_1376B4DF)
            .filter(|v| !v.is_null())
            .and_then(|v| evaluate(v).ok())
            .and_then(|v| match v {
                Value::Vector(vec) if vec.iter().all(|c| c.is_finite()) => {
                    Some([vec[0] as f32, vec[1] as f32, vec[2] as f32])
                }
                _ => None,
            });
        let turns_on_deflect = modify_health
            .get(crate::schema::fields::KNOCKBACK_ADJUST_OVERRIDE_ON_DEFLECT)
            .filter(|v| !v.is_null())
            .is_some_and(|v| match v {
                Json::Bool(b) => *b,
                Json::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
                _ => evaluate(v)
                    .ok()
                    .is_some_and(|val| script_expr::truthy(&val)),
            });
        if (!horizontal.is_finite() || !upward.is_finite())
            || (horizontal == 0.0 && upward == 0.0 && override_vec.is_none())
        {
            return None;
        }
        let mut rings = Vec::new();
        let rows = modify_health
            .get("m_knockbackRings")
            .filter(|rows| !rows.is_null());
        if let Some(rows) = rows {
            for row in rows.as_array()? {
                if row["$"].as_str() != Some("STUStatescriptModifyHealthKnockbackRing") {
                    return None;
                }
                let radius = authored_number(row.get("m_radius"), 0.0, evaluate).ok()? as f32;
                let horizontal = authored_number(
                    row.get(crate::schema::fields::KNOCKBACK_RING_HORIZONTAL),
                    0.0,
                    evaluate,
                )
                .ok()? as f32;
                let upward = authored_number(
                    row.get(crate::schema::fields::KNOCKBACK_UPWARD),
                    0.0,
                    evaluate,
                )
                .ok()? as f32;
                if !radius.is_finite()
                    || radius < 0.0
                    || !horizontal.is_finite()
                    || !upward.is_finite()
                {
                    return None;
                }
                rings.push((radius, [horizontal, upward]));
            }
        }
        rings.sort_by(|a, b| a.0.total_cmp(&b.0));
        Some(Self {
            horizontal,
            upward,
            min_up,
            override_vec,
            turns_on_deflect,
            of_shot: false,
            rings,
        })
    }

    pub fn turns_on_deflect(&self) -> bool {
        self.turns_on_deflect
    }

    pub fn uses_shot_centre(&self) -> bool {
        self.of_shot
    }

    /// Return the knockback adjusted for a deflection along `aim`.
    /// When `turns_on_deflect` (`m_adjustOverrideVecYawAndSourceOnDeflect`) is set,
    /// clears `of_shot` so the caller re-centers on the deflector and rotates the
    /// horizontal `override_vec` onto `aim` while preserving its horizontal speed and Y.
    pub fn deflected_by(&self, aim: [f64; 3]) -> Self {
        if !self.turns_on_deflect {
            return self.clone();
        }
        let mut adjusted = self.clone();
        adjusted.of_shot = false;
        if let Some(vec) = adjusted.override_vec {
            let aim_flat = aim[0].hypot(aim[2]);
            if aim_flat.is_finite() && aim_flat > 0.0 {
                let vec_flat = f64::from(vec[0]).hypot(f64::from(vec[2]));
                let along = vec_flat / aim_flat;
                adjusted.override_vec =
                    Some([(aim[0] * along) as f32, vec[1], (aim[2] * along) as f32]);
            }
        }
        adjusted
    }

    pub fn delta(
        &self,
        point: [f64; 3],
        feet: [f64; 3],
        distance: f64,
        in_damage_range: bool,
        target_scale: f32,
    ) -> Option<[f64; 3]> {
        self.radial_delta(
            [feet[0] - point[0], feet[2] - point[2]],
            distance,
            in_damage_range,
            target_scale,
        )
    }

    pub fn radial_delta(
        &self,
        [x, z]: [f64; 2],
        distance: f64,
        in_damage_range: bool,
        target_scale: f32,
    ) -> Option<[f64; 3]> {
        if target_scale <= 0.0 || !distance.is_finite() {
            return None;
        }
        let scale = self.scale_at(distance, in_damage_range)?;
        let mut delta = if let Some(vec) = self.override_vec {
            [
                f64::from(vec[0] * scale[0] * target_scale),
                f64::from(vec[1] * scale[1] * target_scale),
                f64::from(vec[2] * scale[0] * target_scale),
            ]
        } else {
            let horizontal = f64::from(self.horizontal * scale[0] * target_scale);
            let upward = f64::from(self.upward * scale[1] * target_scale);
            let planar = x.hypot(z);
            if planar > 0.0 {
                [x / planar * horizontal, upward, z / planar * horizontal]
            } else {
                [0.0, upward, 0.0]
            }
        };
        if scale[1] > 0.0 {
            if let Some(min_up) = self.min_up {
                delta[1] = delta[1].max(f64::from(min_up));
            }
        }
        (delta != [0.0; 3] && delta.iter().all(|axis| (*axis as f32).is_finite())).then_some(delta)
    }

    fn scale_at(&self, distance: f64, in_damage_range: bool) -> Option<[f32; 2]> {
        let distance = distance.max(0.0) as f32;
        let Some(&(mut previous, mut scale)) = self.rings.first() else {
            return in_damage_range.then_some([1.0; 2]);
        };
        if distance < previous {
            return Some(scale);
        }
        for &(radius, next) in &self.rings[1..] {
            if distance < radius {
                let share = (distance - previous) / (radius - previous).max(0.0001);
                return Some(std::array::from_fn(|axis| {
                    scale[axis] + (next[axis] - scale[axis]) * share
                }));
            }
            previous = radius;
            scale = next;
        }
        None
    }
}

fn is_shot_centre(volley_node: &Node, modify_health: &Json) -> bool {
    let Some(centre) = modify_health.get(crate::schema::fields::VM_FIELD_C0139FA6) else {
        return false;
    };
    if centre["$"].as_str() != Some("STUConfigVarGetEntityPosition") {
        return false;
    }
    let Some(entity_var) = centre
        .get("m_entity")
        .and_then(|cfg| script_expr::dynamic(cfg).ok().flatten())
    else {
        return false;
    };
    let Some(out_var) = volley_node
        .field(crate::schema::fields::VOLLEY_OUT_PROJECTILE_ID)
        .and_then(|cfg| script_expr::lvalue(cfg).ok().flatten())
    else {
        return false;
    };
    entity_var == out_var
}

#[cfg(test)]
mod tests {
    use super::Knockback;
    use crate::{script_expr::Value, script_graph::Node};
    use serde_json::json;

    #[test]
    fn min_vertical_impulse_acts_as_floor_not_additive_lift() {
        let mut eval = |v: &serde_json::Value| {
            Ok(match v.as_f64() {
                Some(n) => Value::Float(n),
                None => Value::Null,
            })
        };
        // Floor alone with no push, lift, or override vector produces no knockback.
        let floor_only = json!({
            "m_583C208B": 6.0
        });
        assert!(Knockback::from_authored(&floor_only, &mut eval).is_none());

        // Floor lifts upward velocity when below the floor, without replacing lift.
        let below_floor = json!({
            "m_E33EFEE1": 10.0,
            "m_10399AE7": 0.0,
            "m_583C208B": 6.0,
            "m_knockbackRings": [
                { "$": "STUStatescriptModifyHealthKnockbackRing", "m_radius": 5.0, "m_579D7CFF": 1.0, "m_10399AE7": 1.0 }
            ]
        });
        let kb = Knockback::from_authored(&below_floor, &mut eval).expect("knockback");
        assert_eq!(kb.upward, 0.0);
        assert_eq!(kb.min_up, Some(6.0));
        assert_eq!(
            kb.delta([0.0; 3], [2.0, 0.0, 0.0], 2.0, true, 1.0),
            Some([10.0, 6.0, 0.0])
        );

        // Floor does NOT add on top of a higher authored lift.
        let above_floor = json!({
            "m_E33EFEE1": 10.0,
            "m_10399AE7": 8.0,
            "m_583C208B": 6.0,
            "m_knockbackRings": [
                { "$": "STUStatescriptModifyHealthKnockbackRing", "m_radius": 5.0, "m_579D7CFF": 1.0, "m_10399AE7": 1.0 }
            ]
        });
        let kb_high = Knockback::from_authored(&above_floor, &mut eval).expect("knockback");
        assert_eq!(
            kb_high.delta([0.0; 3], [2.0, 0.0, 0.0], 2.0, true, 1.0),
            Some([10.0, 8.0, 0.0])
        );

        // Floor does NOT apply when the ring's lift scalar is 0.
        let zero_lift_ring = json!({
            "m_E33EFEE1": 10.0,
            "m_10399AE7": 0.0,
            "m_583C208B": 6.0,
            "m_knockbackRings": [
                { "$": "STUStatescriptModifyHealthKnockbackRing", "m_radius": 5.0, "m_579D7CFF": 1.0, "m_10399AE7": 0.0 }
            ]
        });
        let kb_flat = Knockback::from_authored(&zero_lift_ring, &mut eval).expect("knockback");
        assert_eq!(
            kb_flat.delta([0.0; 3], [2.0, 0.0, 0.0], 2.0, true, 1.0),
            Some([10.0, 0.0, 0.0])
        );

        // Outside the final ring yields zero impulse (None).
        assert_eq!(kb.delta([0.0; 3], [6.0, 0.0, 0.0], 5.0, true, 1.0), None);
        assert_eq!(kb.delta([0.0; 3], [8.0, 0.0, 0.0], 8.0, true, 1.0), None);
    }

    #[test]
    fn deflected_override_vec_rotates_horizontal_onto_aim_and_preserves_y() {
        let mh = json!({
            "m_1376B4DF": [3.0, 5.0, 4.0],
            "m_adjustOverrideVecYawAndSourceOnDeflect": true,
            "m_knockbackRings": [
                { "$": "STUStatescriptModifyHealthKnockbackRing", "m_radius": 10.0, "m_579D7CFF": 1.0, "m_10399AE7": 1.0 }
            ]
        });
        let kb = Knockback::from_authored(&mh, &mut |v| {
            if let Some(arr) = v.as_array() {
                Ok(Value::Vector([
                    arr[0].as_f64().unwrap(),
                    arr[1].as_f64().unwrap(),
                    arr[2].as_f64().unwrap(),
                ]))
            } else {
                Ok(v.as_f64().map_or(Value::Null, Value::Float))
            }
        })
        .expect("override vec knockback");
        assert!(kb.turns_on_deflect());
        let deflected = kb.deflected_by([0.0, 0.5, -1.0]);
        let impulse = deflected
            .delta([0.0; 3], [1.0, 0.0, 0.0], 1.0, true, 1.0)
            .expect("deflected impulse");
        // Original horizontal speed is hypot(3, 4) = 5.0; aim points along -Z.
        assert!((impulse[0]).abs() < 1e-5, "got {impulse:?}");
        assert!((impulse[1] - 5.0).abs() < 1e-5, "got {impulse:?}");
        assert!((impulse[2] + 5.0).abs() < 1e-5, "got {impulse:?}");

        // Without TurnsOnDeflect, override_vec is unchanged.
        let mut mh_fixed = mh.clone();
        mh_fixed["m_adjustOverrideVecYawAndSourceOnDeflect"] = json!(false);
        let kb_fixed = Knockback::from_authored(&mh_fixed, &mut |v| {
            if let Some(arr) = v.as_array() {
                Ok(Value::Vector([
                    arr[0].as_f64().unwrap(),
                    arr[1].as_f64().unwrap(),
                    arr[2].as_f64().unwrap(),
                ]))
            } else {
                Ok(v.as_f64().map_or(Value::Null, Value::Float))
            }
        })
        .expect("fixed override vec knockback");
        assert!(!kb_fixed.turns_on_deflect());
        assert_eq!(kb_fixed.deflected_by([0.0, 0.0, -1.0]), kb_fixed);
    }

    #[test]
    fn from_authored_for_shot_detects_out_projectile_id_centre() {
        let proj_var = json!({
            "$": "STUConfigVarDynamic",
            "m_identifier": 20360
        });
        let node: Node = serde_json::from_value(json!({
            "pos": 0,
            "class": "STUStatescriptStateProjectileVolley",
            "uid": 1,
            "rid": 1,
            "remote": 0,
            "state": 1,
            "state_behavior": null,
            "action_behavior": null,
            "host_event_entry": null,
            "client_only": false,
            "server_only": true,
            "fields": {
                "m_out_ProjectileID": proj_var
            }
        }))
        .expect("volley node");
        let mh = json!({
            "m_E33EFEE1": 6.0,
            "m_583C208B": 3.0,
            "m_C0139FA6": {
                "$": "STUConfigVarGetEntityPosition",
                "m_entity": proj_var
            }
        });
        let kb = Knockback::from_authored_for_shot(&node, &mh, &mut |v| {
            Ok(v.as_f64().map_or(Value::Null, Value::Float))
        })
        .expect("shot knockback");
        assert!(kb.uses_shot_centre());

        let deflected = Knockback {
            turns_on_deflect: true,
            ..kb.clone()
        }
        .deflected_by([1.0, 0.0, 0.0]);
        assert!(!deflected.uses_shot_centre());
    }

    #[test]
    fn knockback_reads_m_792f0b4d_fallback_and_evaluates_stu_rings() {
        let mh = json!({
            "m_E33EFEE1": 0.0,
            "m_792F0B4D": 12.0,
            "m_10399AE7": 6.0
        });
        let kb = Knockback::from_authored(&mh, &mut |v| {
            Ok(match v.as_f64() {
                Some(n) => Value::Float(n),
                None => Value::Null,
            })
        })
        .expect("m_792F0B4D fallback should build Knockback");
        assert_eq!(kb.horizontal, 12.0);
        assert_eq!(kb.upward, 6.0);

        let ground_delta = kb
            .delta([0.0, 0.0, 0.0], [3.0, 0.0, 0.0], 3.0, true, 1.0)
            .unwrap();
        let elevated_delta = kb
            .delta([0.0, 2.5, 0.0], [3.0, 0.0, 0.0], 3.0, true, 1.0)
            .unwrap();
        assert_eq!(ground_delta, [12.0, 6.0, 0.0]);
        assert_eq!(elevated_delta, [12.0, 6.0, 0.0]);

        let ringed = json!({
            "m_E33EFEE1": 10.0,
            "m_10399AE7": 4.0,
            "m_knockbackRings": [
                { "$": "STUStatescriptModifyHealthKnockbackRing", "m_radius": 0.0, "m_579D7CFF": 1.0, "m_10399AE7": 1.0 },
                { "$": "STUStatescriptModifyHealthKnockbackRing", "m_radius": 5.0, "m_579D7CFF": 0.25, "m_10399AE7": 0.25 }
            ]
        });
        let kb_ringed = Knockback::from_authored(&ringed, &mut |v| {
            Ok(match v.as_f64() {
                Some(n) => Value::Float(n),
                None => Value::Null,
            })
        })
        .unwrap();
        let near = kb_ringed
            .delta([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 0.0, true, 1.0)
            .unwrap();
        let mid = kb_ringed
            .delta([0.0, 0.0, 0.0], [3.0, 0.0, 0.0], 3.0, true, 1.0)
            .unwrap();
        assert_eq!(near, [10.0, 4.0, 0.0]);
        assert!(mid[0] < near[0] && mid[1] < near[1]);

        let parent_only = json!({
            "m_792F0B4D": 7.0,
            "m_49F60FB8": 1,
            "m_modifyHealth": { "m_E33EFEE1": 0.0, "m_10399AE7": 0.0 }
        });
        let kb_parent = Knockback::from_authored_with_parent(
            &parent_only["m_modifyHealth"],
            Some(&parent_only),
            &mut |v| {
                Ok(match v.as_f64() {
                    Some(n) => Value::Float(n),
                    None => Value::Null,
                })
            },
        )
        .expect("parent m_792F0B4D fallback should build Knockback");
        assert_eq!(kb_parent.horizontal, 7.0);
    }
}
