//! 3D viewing of model space: a parallel (orthographic) view along any direction, as AutoCAD's
//! VPOINT, -VIEW presets (Top, Front, SW Isometric …) and 3DORBIT show it.
//!
//! The display list stays 2D: a 3D view draws every object projected onto the view plane, in
//! "view coordinates" (`u` to the right of the screen, `v` up). The plan view (looking down the Z
//! axis, X to the right) projects a point (x, y, z) to (x, y), so world and view coordinates agree
//! there and nothing changes for 2D work.
//!
//! Objects with their own 3D points (lines, 3D polylines, points, 3D faces, solids, traces,
//! polyface meshes, rays, xlines) are projected point by point. Every other object lies in a plane
//! parallel to XY at its elevation, and the projection of such a plane is an affine map of the
//! plane: it is drawn through that map, so circles become ellipses, text leans with its plane and
//! so on, exactly. Block references are drawn through the map of their insertion point's plane
//! (objects inside a block keep the block's plane).

use cadcraft_doc::{Entity, EntityKind};
use cadcraft_geom::{Mat3, Vec2, Vec3};

/// A viewing direction: from the target toward the viewer, given as AutoCAD gives VIEWDIR's angles
/// (the angle in the XY plane from the X axis, and the angle up from the XY plane), in radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View3d {
    pub azimuth: f64,
    pub elevation: f64,
}

/// One of the standard views of the View menu, ViewCube and -VIEW.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Top,
    Bottom,
    Front,
    Back,
    Left,
    Right,
    SwIso,
    SeIso,
    NeIso,
    NwIso,
}

impl Preset {
    pub const ALL: [Preset; 10] =
        [Preset::Top, Preset::Bottom, Preset::Front, Preset::Back, Preset::Left, Preset::Right, Preset::SwIso, Preset::SeIso, Preset::NeIso, Preset::NwIso];

    /// The view direction (target to viewer) AutoCAD uses for the preset.
    pub fn direction(self) -> Vec3 {
        match self {
            Preset::Top => Vec3::new(0.0, 0.0, 1.0),
            Preset::Bottom => Vec3::new(0.0, 0.0, -1.0),
            Preset::Front => Vec3::new(0.0, -1.0, 0.0),
            Preset::Back => Vec3::new(0.0, 1.0, 0.0),
            Preset::Left => Vec3::new(-1.0, 0.0, 0.0),
            Preset::Right => Vec3::new(1.0, 0.0, 0.0),
            Preset::SwIso => Vec3::new(-1.0, -1.0, 1.0),
            Preset::SeIso => Vec3::new(1.0, -1.0, 1.0),
            Preset::NeIso => Vec3::new(1.0, 1.0, 1.0),
            Preset::NwIso => Vec3::new(-1.0, 1.0, 1.0),
        }
    }

    pub fn view(self) -> View3d {
        // Top and Bottom keep X to the right, as AutoCAD shows them.
        View3d::from_direction(self.direction())
    }

    /// The command-line name (as -VIEW takes it, without the underscore).
    pub fn name(self) -> &'static str {
        match self {
            Preset::Top => "Top",
            Preset::Bottom => "Bottom",
            Preset::Front => "Front",
            Preset::Back => "Back",
            Preset::Left => "Left",
            Preset::Right => "Right",
            Preset::SwIso => "SWiso",
            Preset::SeIso => "SEiso",
            Preset::NeIso => "NEiso",
            Preset::NwIso => "NWiso",
        }
    }

    pub fn parse(s: &str) -> Option<Preset> {
        let t = s.trim().trim_start_matches(['_', '-']).to_ascii_lowercase().replace([' ', '-', '_'], "");
        Some(match t.as_str() {
            "top" | "t" | "plan" => Preset::Top,
            "bottom" | "b" => Preset::Bottom,
            "front" | "f" => Preset::Front,
            "back" | "ba" => Preset::Back,
            "left" | "l" => Preset::Left,
            "right" | "r" => Preset::Right,
            "swiso" | "sw" | "southwest" | "swisometric" | "iso" => Preset::SwIso,
            "seiso" | "se" | "southeast" | "seisometric" => Preset::SeIso,
            "neiso" | "ne" | "northeast" | "neisometric" => Preset::NeIso,
            "nwiso" | "nw" | "northwest" | "nwisometric" => Preset::NwIso,
            _ => return None,
        })
    }
}

impl View3d {
    /// The plan view: looking straight down, X to the right and Y up. Projects (x, y, z) to (x, y).
    pub const PLAN: View3d = View3d { azimuth: -std::f64::consts::FRAC_PI_2, elevation: std::f64::consts::FRAC_PI_2 };

    /// The view looking back along `dir` (from the target toward the viewer). A direction straight
    /// up or down keeps X to the right.
    pub fn from_direction(dir: Vec3) -> View3d {
        let h = (dir.x * dir.x + dir.y * dir.y).sqrt();
        if h < 1e-12 {
            let elevation = if dir.z < 0.0 { -std::f64::consts::FRAC_PI_2 } else { std::f64::consts::FRAC_PI_2 };
            return View3d { azimuth: -std::f64::consts::FRAC_PI_2, elevation };
        }
        View3d { azimuth: dir.y.atan2(dir.x), elevation: dir.z.atan2(h) }
    }

    /// Clamped and normalised: the elevation within ±90°, the azimuth within ±180°.
    pub fn normalized(self) -> View3d {
        let half = std::f64::consts::FRAC_PI_2;
        let mut az = self.azimuth.rem_euclid(std::f64::consts::TAU);
        if az > std::f64::consts::PI {
            az -= std::f64::consts::TAU;
        }
        View3d { azimuth: az, elevation: self.elevation.clamp(-half, half) }
    }

    /// Whether this is the plan view (within a hair).
    pub fn is_plan(&self) -> bool {
        let p = View3d::PLAN;
        let d = (self.azimuth - p.azimuth).rem_euclid(std::f64::consts::TAU);
        (self.elevation - p.elevation).abs() < 1e-9 && (d < 1e-9 || std::f64::consts::TAU - d < 1e-9)
    }

    /// The direction from the target toward the viewer (unit length).
    pub fn direction(&self) -> Vec3 {
        let (sa, ca) = self.azimuth.sin_cos();
        let (se, ce) = self.elevation.sin_cos();
        Vec3::new(ce * ca, ce * sa, se)
    }

    /// The screen's right, up and toward-the-viewer directions in world coordinates.
    pub fn axes(&self) -> (Vec3, Vec3, Vec3) {
        let d = self.direction();
        let (sa, ca) = self.azimuth.sin_cos();
        // Right is level (no roll): Z × d, which depends on the azimuth only, so looking straight
        // down or up still has a right.
        let r = Vec3::new(-sa, ca, 0.0);
        let u = cross(d, r);
        (r, u, d)
    }

    /// The point `p` in view coordinates.
    pub fn project(&self, p: Vec3) -> Vec2 {
        let (r, u, _) = self.axes();
        Vec2::new(dot(r, p), dot(u, p))
    }

    /// How far `p` lies toward the viewer.
    pub fn depth(&self, p: Vec3) -> f64 {
        dot(self.direction(), p)
    }

    /// The world point at view coordinates `q` and `depth` toward the viewer.
    pub fn unproject(&self, q: Vec2, depth: f64) -> Vec3 {
        let (r, u, d) = self.axes();
        add(add(scale(r, q.x), scale(u, q.y)), scale(d, depth))
    }

    /// The world point on the plane z = `z` that shows at view coordinates `q`, when the view sees
    /// that plane (not edge-on); else the point at `q` on the plane through the origin facing the
    /// viewer.
    pub fn unproject_to_plane(&self, q: Vec2, z: f64) -> Vec3 {
        let d = self.direction();
        let on = self.unproject(q, 0.0);
        if d.z.abs() < 1e-6 {
            return on;
        }
        let t = (z - on.z) / d.z;
        add(on, scale(d, t))
    }

    /// The map that draws the plane z = `z` (in its own 2D coordinates) in view coordinates.
    pub fn plane_xf(&self, z: f64) -> Mat3 {
        let (r, u, _) = self.axes();
        Mat3 { a: r.x, b: u.x, c: r.y, d: u.y, e: r.z * z, f: u.z * z }
    }
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    a.x * b.x + a.y * b.y + a.z * b.z
}
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x)
}
fn add(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x + b.x, a.y + b.y, a.z + b.z)
}
fn scale(a: Vec3, k: f64) -> Vec3 {
    Vec3::new(a.x * k, a.y * k, a.z * k)
}

/// How a top-level object is drawn in view `v`.
pub(crate) enum Projected {
    /// Through the map of its plane ([`View3d::plane_xf`]).
    Planar(Mat3),
    /// As this copy, its points already in view coordinates (z = 0).
    Copy(Box<Entity>),
}

/// The elevation of the plane a planar object lies in.
fn elevation(k: &EntityKind) -> f64 {
    let z = match k {
        EntityKind::Circle(c) => c.center.z,
        EntityKind::Arc(a) => a.center.z,
        EntityKind::Ellipse(e) => e.center.z,
        EntityKind::LwPolyline(p) => p.elevation,
        EntityKind::Text(t) => t.insert.z,
        EntityKind::MText(t) => t.insert.z,
        EntityKind::AttDef(a) => a.text.insert.z,
        EntityKind::Insert(i) => i.insert.z,
        EntityKind::Hatch(h) => h.elevation,
        EntityKind::Helix(h) => h.center.z,
        _ => 0.0,
    };
    if z.is_finite() { z } else { 0.0 }
}

pub(crate) fn project_entity(e: &Entity, v: &View3d) -> Projected {
    let flat = |p: Vec3| {
        let q = v.project(p);
        Vec3::new(q.x, q.y, 0.0)
    };
    let kind = match &e.kind {
        EntityKind::Line(l) => {
            let mut l = l.clone();
            l.a = flat(l.a);
            l.b = flat(l.b);
            EntityKind::Line(l)
        }
        EntityKind::Point(p) => {
            let mut p = p.clone();
            p.p = flat(p.p);
            EntityKind::Point(p)
        }
        EntityKind::Polyline3d(p) => {
            let mut p = p.clone();
            for q in &mut p.points {
                *q = flat(*q);
            }
            EntityKind::Polyline3d(p)
        }
        EntityKind::Face3d(f) => {
            let mut f = f.clone();
            for q in &mut f.corners {
                *q = flat(*q);
            }
            EntityKind::Face3d(f)
        }
        EntityKind::Solid(s) | EntityKind::Trace(s) => {
            // A 2D solid's corners are in its plane at its elevation (the first corner's Z).
            let mut s = s.clone();
            let z = s.corners[0].z;
            for q in &mut s.corners {
                *q = flat(Vec3::new(q.x, q.y, z));
            }
            if matches!(e.kind, EntityKind::Trace(_)) { EntityKind::Trace(s) } else { EntityKind::Solid(s) }
        }
        EntityKind::PolyfaceMesh(m) => {
            let mut m = m.clone();
            for q in &mut m.vertices {
                *q = flat(*q);
            }
            EntityKind::PolyfaceMesh(m)
        }
        EntityKind::Ray(r) | EntityKind::XLine(r) => {
            let mut r = r.clone();
            let tip = Vec3::new(r.base.x + r.dir.x, r.base.y + r.dir.y, r.base.z + r.dir.z);
            r.base = flat(r.base);
            let t = flat(tip);
            r.dir = Vec3::new(t.x - r.base.x, t.y - r.base.y, 0.0);
            if r.dir.x.abs() < 1e-12 && r.dir.y.abs() < 1e-12 {
                // Seen end-on: a point.
                return Projected::Copy(Box::new(Entity { kind: EntityKind::Point(cadcraft_doc::Point { p: r.base, angle: 0.0 }), ..e.clone() }));
            }
            if matches!(e.kind, EntityKind::Ray(_)) { EntityKind::Ray(r) } else { EntityKind::XLine(r) }
        }
        k => return Projected::Planar(v.plane_xf(elevation(k))),
    };
    Projected::Copy(Box::new(Entity { kind, ..e.clone() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec2, b: Vec2) -> bool {
        (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9
    }

    #[test]
    fn plan_projects_to_xy() {
        let p = Vec3::new(3.0, 4.0, 5.0);
        assert!(close(View3d::PLAN.project(p), Vec2::new(3.0, 4.0)));
        assert!(View3d::PLAN.is_plan());
        assert!(Preset::Top.view().is_plan());
        let m = View3d::PLAN.plane_xf(7.0);
        assert!(close(m.apply(Vec2::new(2.0, -1.0)), Vec2::new(2.0, -1.0)));
    }

    #[test]
    fn front_view_shows_x_right_and_z_up() {
        let v = Preset::Front.view();
        assert!(close(v.project(Vec3::new(3.0, 9.0, 5.0)), Vec2::new(3.0, 5.0)));
        let r = Preset::Right.view();
        // Looking from +X: Y to the right, Z up.
        assert!(close(r.project(Vec3::new(9.0, 3.0, 5.0)), Vec2::new(3.0, 5.0)));
        let l = Preset::Left.view();
        assert!(close(l.project(Vec3::new(9.0, 3.0, 5.0)), Vec2::new(-3.0, 5.0)));
        let b = Preset::Back.view();
        assert!(close(b.project(Vec3::new(3.0, 9.0, 5.0)), Vec2::new(-3.0, 5.0)));
    }

    #[test]
    fn iso_view_keeps_z_up_and_plane_map_agrees() {
        let v = Preset::SwIso.view();
        let up = v.project(Vec3::new(0.0, 0.0, 1.0));
        assert!(up.x.abs() < 1e-9 && up.y > 0.0);
        let p = Vec3::new(2.0, -3.0, 4.0);
        assert!(close(v.plane_xf(4.0).apply(Vec2::new(2.0, -3.0)), v.project(p)));
        let q = v.unproject_to_plane(v.project(Vec3::new(5.0, 6.0, 0.0)), 0.0);
        assert!((q.x - 5.0).abs() < 1e-9 && (q.y - 6.0).abs() < 1e-9 && q.z.abs() < 1e-9);
    }

    #[test]
    fn presets_parse() {
        for p in Preset::ALL {
            assert_eq!(Preset::parse(p.name()), Some(p));
            assert_eq!(Preset::parse(&format!("_{}", p.name())), Some(p));
        }
        assert_eq!(Preset::parse("nope"), None);
    }
}

/// A copy of `d` whose model space holds every object as view `v` shows it, in view coordinates:
/// for picking, selecting and measuring extents in a 3D view with the plan-view tools. Objects
/// drawn through their plane's map are moved by it ([`EntityKind::transform`]); a block reference
/// keeps its block, so its contents follow approximately when the map is not a similarity.
pub fn project_model(d: &cadcraft_doc::Drawing, v: &View3d) -> cadcraft_doc::Drawing {
    let mut p = d.clone();
    if v.is_plan() {
        return p;
    }
    p.model.modify_each(
        |e| {
            Some(match project_entity(e, v) {
                Projected::Copy(c) => c.kind,
                Projected::Planar(m) => {
                    let mut k = e.kind.clone();
                    k.transform(&m);
                    k
                }
            })
        },
        |e, k| e.kind = k,
    );
    p
}
