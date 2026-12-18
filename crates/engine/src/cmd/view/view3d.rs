//! 3D views of model space: VPOINT, PLAN, the View > 3D Views presets (Top, Front, SW Isometric
//! …) and 3DORBIT. The view is a parallel projection along a direction ([`View3d`]); the plan
//! view (looking down Z) is the drawing as before.

use cadcraft_geom::{Vec2, Vec3};
use cadcraft_render::{View3d, ViewPreset};
use serde_json::{Value, json};

use crate::cmd::{CommandSpec, bad, bool_or, f64_or};
use crate::error::EngineError;
use crate::{Accept, Input, Interactive, Prompt, Result, Session, Space, Step};

/// The prompt of 3DORBIT; [`Session::orbit_active`] recognises the mode by it.
const ORBIT_PROMPT: &str = "Drag to orbit; press Esc or Enter to exit";

/// Degrees the view turns per pixel of an orbit drag.
const ORBIT_DEG_PER_PX: f64 = 0.4;

pub(super) fn specs() -> Vec<CommandSpec> {
    macro_rules! preset {
        ($id:literal, $label:literal, $p:expr) => {
            CommandSpec::new($id, $label, |s, p| run_preset(s, $p, bool_or(p, "fit", true)))
                .menu(&["View", "3D Views", $label])
                .params("{fit?: bool (default true)}")
                .noundo()
                .transparent()
        };
    }
    vec![
        preset!("view3d.top", "Top", ViewPreset::Top),
        preset!("view3d.bottom", "Bottom", ViewPreset::Bottom),
        preset!("view3d.left", "Left", ViewPreset::Left),
        preset!("view3d.right", "Right", ViewPreset::Right),
        preset!("view3d.front", "Front", ViewPreset::Front),
        preset!("view3d.back", "Back", ViewPreset::Back),
        preset!("view3d.swiso", "SW Isometric", ViewPreset::SwIso),
        preset!("view3d.seiso", "SE Isometric", ViewPreset::SeIso),
        preset!("view3d.neiso", "NE Isometric", ViewPreset::NeIso),
        preset!("view3d.nwiso", "NW Isometric", ViewPreset::NwIso),
        CommandSpec::new("vpoint", "Viewpoint", run_vpoint)
            .menu(&["View", "3D Views", "Viewpoint"])
            .params("{vector?: [x,y,z] (from the target toward the viewer), preset?: top|bottom|front|back|left|right|swiso|seiso|neiso|nwiso, fit?: bool (default true)}")
            .noundo()
            .interactive(|_| Ok(Box::new(VpointM))),
        CommandSpec::new("plan", "Plan View", |s, p| run_preset(s, ViewPreset::Top, bool_or(p, "fit", true)))
            .menu(&["View", "3D Views", "Plan View"])
            .params("{fit?: bool (default true)}")
            .noundo(),
        CommandSpec::new("view3d.set", "Set 3D View", run_set)
            .params("{azimuth: degrees in XY from the X axis, elevation: degrees up from XY, fit?: bool (default false)}")
            .noundo()
            .transparent(),
        CommandSpec::new("view3d.get", "Get 3D View", |s, _| {
            let v = s.state()?.view3d.unwrap_or(View3d::PLAN).normalized();
            let d = v.direction();
            Ok(json!({"azimuth": v.azimuth.to_degrees(), "elevation": v.elevation.to_degrees(), "direction": [d.x, d.y, d.z], "plan": v.is_plan(), "preset": preset_of(&v).map(ViewPreset::name)}))
        })
        .noundo(),
        CommandSpec::new("3dorbit", "Orbit", run_orbit)
            .menu(&["View", "Orbit"])
            .alias(&["3do", "orbit"])
            .params("{azimuth?: degrees to turn about Z, elevation?: degrees to tilt} (interactive: drag to orbit)")
            .noundo()
            .transparent()
            .interactive(|_| Ok(Box::new(OrbitM))),
    ]
}

/// The preset `v` shows, if it is one.
fn preset_of(v: &View3d) -> Option<ViewPreset> {
    let d = v.direction();
    ViewPreset::ALL.iter().copied().find(|p| {
        let e = p.view().direction();
        (d.x - e.x).abs() < 1e-6 && (d.y - e.y).abs() < 1e-6 && (d.z - e.z).abs() < 1e-6
    })
}

fn not_in_model(s: &Session) -> Option<&'static str> {
    let st = s.state().ok()?;
    if st.block_edit.is_some() {
        Some("3D views are not available in the Block Editor.")
    } else if st.space != Space::Model || st.mspace.is_some() {
        Some("3D views are only available in model space (the Model tab).")
    } else {
        None
    }
}

impl Session {
    /// Show model space along `v` (the plan view for a plan direction). The point of the drawing
    /// at the middle of the screen stays there when `fit` is off; with `fit` the view fits the
    /// drawing's extents as the new direction shows them (ZOOM Extents).
    pub fn set_view3d(&mut self, v: View3d, fit: bool) -> Result<()> {
        if let Some(m) = not_in_model(self) {
            return Err(EngineError::Other(m.into()));
        }
        let v = v.normalized();
        let pivot = self.orbit_pivot()?;
        let old = self.state()?.view3d.unwrap_or(View3d::PLAN);
        let st = self.state_mut()?;
        let view = st.view();
        st.view3d = if v.is_plan() { None } else { Some(v) };
        if fit {
            self.zoom_extents()?;
        } else {
            // Keep the pivot where it was on screen.
            let c = v.project(pivot) + (view.center - old.project(pivot));
            self.state_mut()?.set_view_quiet(crate::View { center: c, ..view });
        }
        Ok(())
    }

    /// The point 3D views turn about: the middle of the drawing's model-space extents, in 3D.
    fn orbit_pivot(&self) -> Result<Vec3> {
        // One projection per drawing revision: a drag calls this on every mouse move.
        static PIVOT: std::sync::Mutex<Option<((u64, u64, usize), Vec3)>> = std::sync::Mutex::new(None);
        let st = self.state()?;
        let key = (st.uid, st.revision, std::sync::Arc::as_ptr(&st.doc) as usize);
        if let Some((k, p)) = *PIVOT.lock().unwrap_or_else(|e| e.into_inner())
            && k == key
        {
            return Ok(p);
        }
        let p = self.orbit_pivot_uncached()?;
        *PIVOT.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, p));
        Ok(p)
    }

    fn orbit_pivot_uncached(&self) -> Result<Vec3> {
        let st = self.state()?;
        let d = &st.doc;
        let top = d.extents(&Space::Model);
        if top.is_empty() {
            return Ok(Vec3::ZERO);
        }
        let c = top.center();
        // The Z range shows in a front view as its vertical extent.
        let front = cadcraft_render::project_model(d, &ViewPreset::Front.view()).extents(&Space::Model);
        let z = if front.is_empty() { 0.0 } else { front.center().y };
        Ok(Vec3::new(c.x, c.y, if z.is_finite() { z } else { 0.0 }))
    }

    /// Whether 3DORBIT is waiting for drags.
    pub fn orbit_active(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.id == "3dorbit") && self.current_prompt().is_some_and(|p| p.message == ORBIT_PROMPT)
    }

    /// Turn the 3D view by a drag of `dx`, `dy` screen pixels (y down): dragging right turns the
    /// model to the right, dragging down shows it more from above. Works any time (Shift + middle
    /// drag); 3DORBIT's left drag uses it too. Only the view changes, as with a pan.
    pub fn orbit_by(&mut self, dx: f64, dy: f64) -> Result<()> {
        if !dx.is_finite() || !dy.is_finite() || not_in_model(self).is_some() {
            return Ok(());
        }
        let v = self.state()?.view3d.unwrap_or(View3d::PLAN);
        let k = ORBIT_DEG_PER_PX.to_radians();
        let half = std::f64::consts::FRAC_PI_2;
        let nv = View3d { azimuth: v.azimuth - dx * k, elevation: (v.elevation + dy * k).clamp(-half, half) };
        self.set_view3d(nv, false)
    }
}

fn run_preset(s: &mut Session, p: ViewPreset, fit: bool) -> Result<Value> {
    s.set_view3d(p.view(), fit)?;
    Ok(json!({"preset": p.name(), "message": format!("Regenerating model: {} view.", p.name())}))
}

fn run_set(s: &mut Session, p: &Value) -> Result<Value> {
    let az = f64_or(p, "azimuth", f64::NAN);
    let el = f64_or(p, "elevation", f64::NAN);
    if !az.is_finite() || !el.is_finite() || el.abs() > 90.0 {
        return Err(bad("view3d.set", "`azimuth` and `elevation` (degrees, elevation from -90 to 90) are required"));
    }
    s.set_view3d(View3d { azimuth: az.to_radians(), elevation: el.to_radians() }, bool_or(p, "fit", false))?;
    Ok(json!({}))
}

fn vector_of(t: &str) -> Option<Vec3> {
    let n: Vec<f64> = t.split(',').map(|x| x.trim().parse::<f64>()).collect::<std::result::Result<_, _>>().ok()?;
    match n[..] {
        [x, y, z] if x.is_finite() && y.is_finite() && z.is_finite() && (x != 0.0 || y != 0.0 || z != 0.0) => Some(Vec3::new(x, y, z)),
        _ => None,
    }
}

fn run_vpoint(s: &mut Session, p: &Value) -> Result<Value> {
    let fit = bool_or(p, "fit", true);
    if let Some(pr) = p.get("preset").and_then(Value::as_str) {
        let pr = ViewPreset::parse(pr).ok_or_else(|| bad("vpoint", "unknown preset"))?;
        return run_preset(s, pr, fit);
    }
    let v = p.get("vector").and_then(Value::as_array).and_then(|a| {
        let n: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
        match n[..] {
            [x, y, z] if x != 0.0 || y != 0.0 || z != 0.0 => Some(Vec3::new(x, y, z)),
            _ => None,
        }
    });
    let Some(v) = v else { return Err(bad("vpoint", "`vector` [x,y,z] (not all 0) or `preset` is required")) };
    s.set_view3d(View3d::from_direction(v), fit)?;
    Ok(json!({}))
}

/// VPOINT on the command line: a view direction x,y,z or a preset.
struct VpointM;

impl Interactive for VpointM {
    fn name(&self) -> &'static str {
        "VPOINT"
    }
    fn begin(&mut self, s: &mut Session) -> Result<Step> {
        if let Some(m) = not_in_model(s) {
            return Err(EngineError::Other(m.into()));
        }
        let v = s.state()?.view3d.unwrap_or(View3d::PLAN).direction();
        s.echo(format!("Current view direction: VIEWDIR={:.4},{:.4},{:.4}", v.x, v.y, v.z));
        Ok(Step::Continue)
    }
    fn prompt(&self, _s: &Session) -> Prompt {
        Prompt::new("Specify a view point (x,y,z) or", Accept { point: true, text: true, enter: true, ..Accept::default() })
            .kw(&["Top", "Bottom", "Front", "BAck", "Left", "Right", "SWiso", "SEiso", "NEiso", "NWiso"])
    }
    fn input(&mut self, s: &mut Session, i: Input) -> Result<Step> {
        let v = match &i {
            Input::Enter | Input::Cancel => return Ok(Step::Done),
            Input::Point(p) => {
                let z = s.point_z();
                if *p == Vec2::ZERO && z == 0.0 {
                    return Err(EngineError::Other("A view point of 0,0,0 has no direction.".into()));
                }
                View3d::from_direction(Vec3::new(p.x, p.y, z))
            }
            Input::Text(t) | Input::Keyword(t) => {
                let t = t.trim();
                if let Some(d) = vector_of(t) {
                    View3d::from_direction(d)
                } else if let Some(p) = ViewPreset::parse(t) {
                    p.view()
                } else {
                    return Err(EngineError::Other("Requires a view point x,y,z or an option keyword.".into()));
                }
            }
            _ => return Ok(Step::Continue),
        };
        s.set_view3d(v, true)?;
        s.echo("Regenerating model.");
        Ok(Step::Done)
    }
}

fn run_orbit(s: &mut Session, p: &Value) -> Result<Value> {
    let az = f64_or(p, "azimuth", 0.0);
    let el = f64_or(p, "elevation", 0.0);
    let v = s.state()?.view3d.unwrap_or(View3d::PLAN);
    let half = std::f64::consts::FRAC_PI_2;
    s.set_view3d(View3d { azimuth: v.azimuth + az.to_radians(), elevation: (v.elevation + el.to_radians()).clamp(-half, half) }, false)?;
    let v = s.state()?.view3d.unwrap_or(View3d::PLAN);
    Ok(json!({"azimuth": v.azimuth.to_degrees(), "elevation": v.elevation.to_degrees()}))
}

/// 3DORBIT: dragging with the left button turns the view about the middle of the drawing until
/// Esc or Enter.
struct OrbitM;

impl Interactive for OrbitM {
    fn name(&self) -> &'static str {
        "3DORBIT"
    }
    fn begin(&mut self, s: &mut Session) -> Result<Step> {
        if let Some(m) = not_in_model(s) {
            return Err(EngineError::Other(m.into()));
        }
        s.echo("Press Esc or Enter to exit, or right-click to display shortcut-menu.");
        Ok(Step::Continue)
    }
    fn prompt(&self, _s: &Session) -> Prompt {
        Prompt::new(ORBIT_PROMPT, Accept { enter: true, ..Accept::default() })
    }
    fn input(&mut self, _s: &mut Session, i: Input) -> Result<Step> {
        match i {
            Input::Enter | Input::Cancel => Ok(Step::Done),
            _ => Ok(Step::Continue),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cadcraft_doc::EntityKind;

    /// A 100-long line along X and a 50-tall line up Z at the origin.
    fn session() -> Session {
        let mut s = Session::new();
        s.execute("line", &json!({"points": [[0, 0], [100, 0]]})).unwrap();
        s.cmdline("line 0,0,0 0,0,50").unwrap();
        s.cmdline("").unwrap();
        s
    }

    fn vertical(s: &Session) -> cadcraft_doc::Handle {
        s.doc().unwrap().model.iter().find(|e| matches!(&e.kind, EntityKind::Line(l) if (l.b.z - l.a.z).abs() > 1.0)).unwrap().handle
    }

    #[test]
    fn presets_turn_the_view_and_fit_what_it_shows() {
        let mut s = session();
        assert!(s.view3d().is_none());
        s.execute("view3d.front", &Value::Null).unwrap();
        let v = s.view3d().expect("front is a 3D view");
        assert!(v.project(Vec3::new(0.0, 0.0, 50.0)).y > 49.0);
        // The extents fit the 100 x 50 front face, not the flat plan.
        let view = s.state().unwrap().view();
        assert!((view.center.y - 25.0).abs() < 1.0, "{view:?}");
        s.execute("plan", &Value::Null).unwrap();
        assert!(s.view3d().is_none());
        assert!(s.state().unwrap().view3d.is_none());
    }

    #[test]
    fn a_click_in_a_front_view_picks_what_the_screen_shows() {
        let mut s = session();
        let h = vertical(&s);
        // In plan the vertical line is a dot at the origin: a click at (0, 25) finds nothing.
        s.idle_click(Vec2::new(0.0, 25.0), false).unwrap();
        assert!(!s.state().unwrap().selection.contains(&h));
        s.cmdline("-view _front").unwrap();
        assert!(s.view3d().is_some());
        s.idle_click(Vec2::new(0.0, 25.0), false).unwrap();
        assert!(s.state().unwrap().selection.contains(&h), "the vertical line is picked in the front view");
    }

    #[test]
    fn vpoint_takes_a_vector_or_a_preset() {
        let mut s = session();
        s.cmdline("vpoint").unwrap();
        s.cmdline("1,-1,1").unwrap();
        let v = s.view3d().expect("vpoint 1,-1,1 is a 3D view");
        let d = v.direction();
        assert!((d.x - d.z).abs() < 1e-9 && (d.x + d.y).abs() < 1e-9, "{d:?}");
        s.cmdline("vpoint").unwrap();
        s.cmdline("top").unwrap();
        assert!(s.view3d().is_none());
        s.execute("vpoint", &json!({"preset": "swiso"})).unwrap();
        let g = s.execute("view3d.get", &Value::Null).unwrap();
        assert_eq!(g["preset"], "SWiso");
    }

    #[test]
    fn orbit_turns_about_the_middle_of_the_drawing() {
        let mut s = session();
        s.execute("view3d.front", &Value::Null).unwrap();
        let pivot = Vec3::new(50.0, 0.0, 25.0);
        let before = s.state().unwrap().view();
        let on_screen = |s: &Session| s.view3d().unwrap().project(pivot) - s.state().unwrap().view().center;
        let a = on_screen(&s);
        s.orbit_by(40.0, 30.0).unwrap();
        let b = on_screen(&s);
        assert!((a - b).len() < 1e-6, "the pivot stays put on screen: {a:?} {b:?}");
        assert_eq!(s.state().unwrap().view().height, before.height);
        let r = s.execute("3dorbit", &json!({"azimuth": 90})).unwrap();
        assert!(r["azimuth"].as_f64().is_some());
        s.cmdline("3dorbit").unwrap();
        assert!(s.orbit_active());
        s.cmdline("").unwrap();
        assert!(!s.orbit_active());
    }

    #[test]
    fn a_point_clicked_in_a_3d_view_lands_on_the_xy_plane() {
        let mut s = session();
        s.execute("view3d.swiso", &Value::Null).unwrap();
        let v = s.view3d().unwrap();
        let w = Vec3::new(30.0, 40.0, 0.0);
        let q = s.screen_point(v.project(w));
        assert!((q - w.xy()).len() < 1e-9, "{q:?}");
    }

    #[test]
    fn layouts_keep_the_plan_view() {
        let mut s = session();
        s.execute("view3d.front", &Value::Null).unwrap();
        s.execute("layout.set", &json!({"name": "Layout1"})).unwrap();
        assert!(s.view3d().is_none());
        assert!(s.execute("view3d.front", &Value::Null).is_err());
    }
}
