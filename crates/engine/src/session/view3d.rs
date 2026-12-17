//! The 3D view of model space ([`DocState::view3d`]): what the plan-view tools (picking,
//! selection windows, ZOOM Extents) see in it.

use super::{Arc, Drawing, Result, Session, Space, Vec2, Vec3};
use cadcraft_render::View3d;
use std::sync::Mutex;

/// The last projected copy of a drawing ([`Session::pick_doc`]), keyed by the drawing's identity,
/// its revision and the view: one projection serves every pick until something changes.
type PickCache = Option<((u64, u64, usize, u64, u64), Arc<Drawing>)>;
static PICK_DOC: Mutex<PickCache> = Mutex::new(None);

impl Session {
    /// The 3D view model space is shown in, when it is not the plan view: model space is being
    /// edited outside a layout viewport and the Block Editor, and VPOINT, a -VIEW preset or
    /// 3DORBIT turned the view.
    pub fn view3d(&self) -> Option<View3d> {
        let st = self.state().ok()?;
        if st.space != Space::Model || st.mspace.is_some() || st.block_edit.is_some() {
            return None;
        }
        st.view3d.filter(|v| !v.is_plan())
    }

    /// The drawing as the current 3D view shows it ([`cadcraft_render::project_model`]), for
    /// picking and selecting at screen points; the drawing itself in the plan view.
    pub fn pick_doc(&self) -> Result<Arc<Drawing>> {
        let st = self.state()?;
        let Some(v) = self.view3d() else { return Ok(st.doc.clone()) };
        let key = (st.uid, st.revision, Arc::as_ptr(&st.doc) as usize, v.azimuth.to_bits(), v.elevation.to_bits());
        let mut cache = PICK_DOC.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((k, d)) = cache.as_ref()
            && *k == key
        {
            return Ok(d.clone());
        }
        let d = Arc::new(cadcraft_render::project_model(&st.doc, &v));
        *cache = Some((key, d.clone()));
        Ok(d)
    }

    /// A point the user clicked, as a command takes it: in a 3D view the screen point lies in
    /// view coordinates, and a command gets the point of the XY plane (Z = 0) under it, as
    /// AutoCAD gives points on the UCS plane. Points stay as they are in the plan view and while
    /// objects are being selected (selection works on what the screen shows).
    pub fn screen_point(&self, p: Vec2) -> Vec2 {
        let Some(v) = self.view3d() else { return p };
        if self.current_prompt().is_some_and(|pr| pr.accept.select) {
            return p;
        }
        let w = v.unproject_to_plane(p, 0.0);
        if w.x.is_finite() && w.y.is_finite() { w.xy() } else { p }
    }

    /// Where a world point shows on screen: itself in the plan view, its projection in a 3D view.
    pub fn view_point(&self, p: Vec3) -> Vec2 {
        match self.view3d() {
            Some(v) => v.project(p),
            None => p.xy(),
        }
    }
}
