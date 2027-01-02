//! A reflected flight changes combat ownership while retaining its launch identity.

use super::*;

impl ProjectileFlight {
    pub(crate) fn with_post_bounce_fuse(mut self, fuse: Option<f64>) -> Self {
        self.post_bounce_fuse = fuse.filter(|f| f.is_finite() && *f > 0.0);
        if self.post_bounce_fuse.is_some() && self.ballistics.blast.is_some() {
            self.expiry_blast = true;
        }
        self
    }

    pub(crate) fn with_sticky_delay(mut self, delay: Option<f64>) -> Self {
        self.sticky_delay = delay.filter(|d| d.is_finite() && *d > 0.0);
        self
    }

    pub(crate) fn with_effects(
        mut self,
        direct_effect: Option<u64>,
        blast_effect: Option<u64>,
    ) -> Self {
        self.direct_effect = direct_effect;
        self.blast_effect = blast_effect;
        self
    }

    pub(crate) fn with_direct_knockback(mut self, knockback: Option<Knockback>) -> Self {
        self.direct_knockback = knockback;
        self
    }

    pub(crate) fn direct_impulse(
        &self,
        landing_point: Vec3,
        target_feet: Vec3,
        total_distance: f64,
    ) -> Option<Vec3> {
        let kb = self.direct_knockback.as_ref()?;
        // Aligned with OpenWatch `internal/game/combat/knock.go` (`deflectedBy`, `shotKnockOf`):
        // a deflected `TurnsOnDeflect` knockback re-centers on the deflector point, and a
        // volley `m_out_ProjectileID` centre uses the projectile landing point.
        let origin = if let Some(deflected_origin) = self.deflected_knockback_origin {
            deflected_origin
        } else if kb.uses_shot_centre() {
            landing_point
        } else {
            self.recent_positions
                .first()
                .copied()
                .unwrap_or(self.position)
        };
        kb.delta(origin, target_feet, total_distance, true, 1.0)
    }

    pub(crate) fn combat_owner(&self) -> Option<(u32, u8)> {
        self.deflected_owner
    }

    /// The room admits facing-valid controllers for this physical segment.
    /// Interception precedes attachment, direct effects, and splash delivery.
    pub(crate) fn set_contact_interceptors(&mut self, actors: impl IntoIterator<Item = u32>) {
        self.contact_interceptors.clear();
        for actor in actors {
            if actor != 0 && !self.contact_interceptors.contains(&actor) {
                self.contact_interceptors.push(actor);
                if self.contact_interceptors.len() == 32 {
                    break;
                }
            }
        }
    }

    /// Resume a contacted projectile along the defender's aim. The original
    /// source volley, script actor and transport token remain attached to it.
    pub(crate) fn redirect(
        &mut self,
        source: u32,
        team: u8,
        point: Vec3,
        direction: Vec3,
        tick: u32,
    ) -> bool {
        let length = norm(direction);
        let speed = norm(self.velocity);
        if !self.ended
            || source == 0
            || self.remaining <= 0.0
            || !point.into_iter().chain(direction).all(f64::is_finite)
            || !length.is_finite()
            || length <= EPSILON
            || !speed.is_finite()
            || speed <= EPSILON
        {
            return false;
        }
        let direction = direction.map(|v| v / length);
        self.deflected_owner = Some((source, team));
        // Aligned with OpenWatch `internal/game/combat/knock.go` (`deflectedBy`):
        // rotate horizontal override vector onto deflector aim and re-center source.
        if let Some(kb) = self.direct_knockback.as_ref() {
            if kb.turns_on_deflect() {
                self.direct_knockback = Some(kb.deflected_by(direction));
                self.deflected_knockback_origin = Some(point);
            }
        }
        self.position = along(point, direction, REBOUND_SEPARATION);
        self.direction = direction;
        self.velocity = direction.map(|v| v * speed);
        self.last_tick = Some(tick);
        self.ended = false;
        self.intercepted_actor = None;
        self.stuck = None;
        self.hit_actors.clear();
        self.contact_interceptors.clear();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interception_precedes_sticky_blast_and_redirect_preserves_physical_payload() {
        let hit = HitDefinition {
            tags: crate::script_init::HitTags::EMPTY,
            amount: 20.,
            loadout: Some(0xb40000000000023),
            critical: 1.,
            falloff: None,
        };
        let mut flight = ProjectileFlight::new(
            ProjectileBallistics {
                speed: 20.,
                lifetime: 2.,
                max_distance: Some(30.),
                radius: 0.,
                terrain_radius: 0.,
                sticks_on_impact: false,
                terrain_rebound: None,
                definition: Some(0x400000000000123),
                direct: Some(hit),
                blast: Some(Blast {
                    hit,
                    rings: vec![(3., 1.)],
                    self_damage_scale: 0.,
                    self_knockback_scale: 0.,
                    knockback: None,
                    detonate_on_expiry: false,
                }),
            },
            [0., 1., 0.],
            [0., 0., 1.],
            Some(10),
        )
        .unwrap()
        .with_sticky_delay(Some(0.5));
        flight.script_entity = Some(0x70000123);
        flight.set_contact_interceptors([2]);
        let target = TargetPose {
            feet: [0., 0., 2.],
            height: 2.,
            radius: 0.3,
            eye: 1.6,
        };
        let end = flight
            .advance(20, &[(2, target)], |_, _, _| Ok(None))
            .unwrap()
            .unwrap();
        assert_eq!(end.contact, Some(2));
        assert_eq!(flight.intercepted_actor, Some(2));
        assert!(end.impacts.is_empty());
        assert!(flight.drain_piercing_impacts().is_empty());
        assert!(
            flight.stuck.is_none(),
            "reflection precedes sticky attachment"
        );
        let remaining = flight.remaining;
        assert!(remaining < 2.);
        assert!(flight.redirect(2, 0, end.point, [1., 0., 0.], 20));
        assert_eq!(flight.intercepted_actor, None);
        assert_eq!(flight.script_entity, Some(0x70000123));
        assert_eq!(flight.combat_owner(), Some((2, 0)));
        assert_eq!(flight.remaining, remaining);
        assert_eq!(flight.ballistics.direct, Some(hit));
        assert_eq!(norm(flight.velocity), 20.);
        assert_eq!(flight.sticky_delay, Some(0.5));
        let point = flight.position;
        assert!(
            flight
                .advance(21, &[], |_, _, _| Ok(None))
                .unwrap()
                .is_none()
        );
        assert!(flight.position[0] > point[0]);
        assert_eq!(flight.position[2], point[2]);
    }

    #[test]
    fn redirect_turns_on_deflect_rotates_override_vec_and_recenters_knockback() {
        let mut eval = |v: &serde_json::Value| {
            if let Some(arr) = v.as_array() {
                Ok(Value::Vector([
                    arr[0].as_f64().unwrap(),
                    arr[1].as_f64().unwrap(),
                    arr[2].as_f64().unwrap(),
                ]))
            } else {
                Ok(v.as_f64().map_or(Value::Null, Value::Float))
            }
        };
        let mh = serde_json::json!({
            "m_1376B4DF": [3.0, 4.0, 4.0],
            "m_adjustOverrideVecYawAndSourceOnDeflect": true,
            "m_knockbackRings": [
                { "$": "STUStatescriptModifyHealthKnockbackRing", "m_radius": 10.0, "m_579D7CFF": 1.0, "m_10399AE7": 1.0 }
            ]
        });
        let kb = Knockback::from_authored(&mh, &mut eval).expect("override knockback");
        let mut flight = ProjectileFlight::new(
            ProjectileBallistics {
                speed: 20.,
                lifetime: 2.,
                max_distance: Some(30.),
                radius: 0.,
                terrain_radius: 0.,
                sticks_on_impact: false,
                terrain_rebound: None,
                definition: None,
                direct: None,
                blast: None,
            },
            [0., 1., 0.],
            [0., 0., 1.],
            Some(10),
        )
        .unwrap()
        .with_direct_knockback(Some(kb));
        flight.script_entity = Some(0x7000_0456);
        let deflector_point = [1.0, 1.0, 5.0];
        let target = TargetPose {
            feet: [1.0, 0.0, 5.0],
            height: 2.0,
            radius: 0.3,
            eye: 1.6,
        };
        flight.set_contact_interceptors([7]);
        let end = flight
            .advance(20, &[(7, target)], |_, _, _| Ok(None))
            .unwrap()
            .unwrap();
        assert_eq!(end.contact, Some(7));
        assert!(flight.redirect(7, 1, deflector_point, [-1.0, 0.25, 0.0], 20));
        assert_eq!(flight.script_entity, Some(0x7000_0456));
        assert_eq!(flight.deflected_knockback_origin, Some(deflector_point));
        let imp = flight
            .direct_impulse([0.0, 0.0, 5.0], [0.0, 0.0, 5.0], 1.0)
            .expect("deflected impulse");
        // Original horizontal magnitude hypot(3, 4) = 5.0 rotated onto -X aim; Y preserved.
        assert!((imp[0] + 5.0).abs() < 1e-5, "got {imp:?}");
        assert!((imp[1] - 4.0).abs() < 1e-5, "got {imp:?}");
        assert!(imp[2].abs() < 1e-5, "got {imp:?}");
    }

    #[test]
    fn landing_point_centre_uses_impact_point_instead_of_recent_positions() {
        let proj_var = serde_json::json!({
            "$": "STUConfigVarDynamic",
            "m_identifier": 20360
        });
        let node: Node = serde_json::from_value(serde_json::json!({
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
        let mh = serde_json::json!({
            "m_E33EFEE1": 10.0,
            "m_583C208B": 3.0,
            "m_C0139FA6": {
                "$": "STUConfigVarGetEntityPosition",
                "m_entity": proj_var
            },
            "m_knockbackRings": [
                { "$": "STUStatescriptModifyHealthKnockbackRing", "m_radius": 10.0, "m_579D7CFF": 1.0, "m_10399AE7": 1.0 }
            ]
        });
        let kb = Knockback::from_authored_for_shot(&node, &mh, &mut |v| {
            Ok(v.as_f64().map_or(Value::Null, Value::Float))
        })
        .expect("shot knockback");
        let mut flight = ProjectileFlight::new(
            ProjectileBallistics {
                speed: 20.,
                lifetime: 2.,
                max_distance: Some(30.),
                radius: 0.,
                terrain_radius: 0.,
                sticks_on_impact: false,
                terrain_rebound: None,
                definition: None,
                direct: None,
                blast: None,
            },
            [0., 1., 0.],
            [0., 0., 1.],
            Some(10),
        )
        .unwrap()
        .with_direct_knockback(Some(kb));
        flight.recent_positions.push([0.0, 1.0, 0.0]);
        // Landing point is at Z=10; target is at Z=8 (behind landing point -> push -Z).
        let imp = flight
            .direct_impulse([0.0, 1.0, 10.0], [0.0, 0.0, 8.0], 2.0)
            .expect("landing-point impulse");
        assert!(
            imp[2] < -9.0,
            "expected push away from landing point Z=10 toward Z=8, got {imp:?}"
        );
        assert!(
            (imp[1] - 3.0).abs() < 1e-5,
            "expected min vertical floor 3.0, got {imp:?}"
        );
    }
}
