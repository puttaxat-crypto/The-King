//! Font lists for text styles and MTEXT: every installed font (the Windows Fonts folder, the
//! user's own font folders, CADCraft's built-in fonts and SHX fonts) by family name, in a drop-down
//! that is searched by typing, with each name drawn in its own font and fonts with Lao or Thai
//! letters marked. Previews are drawn by CADCraft's own text engine (the same shaping, Lao and
//! Thai marks and fallback fonts as the drawing), rasterized into small textures.
//!
//! The list is read once in a background thread (family names come from the font files) and read
//! again when the font folders change.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use cadcraft_fonts::{Shaped, TextFont, ttf};
use egui::{Color32, ColorImage, RichText, Sense, TextureHandle, TextureOptions, pos2, vec2};

/// One font of the list.
#[derive(Clone, Debug)]
pub struct FontEntry {
    /// What a text style stores: the file name (`arial.ttf`), a family name for a face in a font
    /// collection, a built-in font's name, or an SHX file (`romans.shx`).
    pub value: String,
    /// The name shown.
    pub family: String,
    /// The file, for drawing the name in its own font (none for built-in fonts and SHX).
    pub path: Option<PathBuf>,
    pub index: u32,
    pub lao: bool,
    pub thai: bool,
    pub shx: bool,
}

#[derive(Default)]
struct Index {
    generation: Option<u64>,
    building: bool,
    entries: Arc<Vec<FontEntry>>,
}

fn index() -> &'static Mutex<Index> {
    static I: OnceLock<Mutex<Index>> = OnceLock::new();
    I.get_or_init(|| Mutex::new(Index::default()))
}

/// The font list, read in the background the first time (and when the font folders change);
/// empty until it is ready, with a repaint asked for when it is.
pub fn fonts(ctx: &egui::Context) -> Arc<Vec<FontEntry>> {
    let generation = ttf::generation().wrapping_add(cadcraft_fonts::shx::generation().wrapping_mul(1_000_003));
    let mut g = index().lock().unwrap_or_else(PoisonError::into_inner);
    if g.generation != Some(generation) && !g.building {
        g.building = true;
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("font-list".into()).spawn(move || {
            let entries = build();
            let mut g = index().lock().unwrap_or_else(PoisonError::into_inner);
            g.entries = Arc::new(entries);
            g.generation = Some(generation);
            g.building = false;
            ctx.request_repaint();
        });
        if spawned.is_err() {
            g.building = false;
            g.generation = Some(generation);
        }
    }
    g.entries.clone()
}

/// Whether the list is still being read.
pub fn loading() -> bool {
    index().lock().unwrap_or_else(PoisonError::into_inner).building
}

/// Font files larger than this are listed by file name only.
const MAX_READ: u64 = 96 << 20;
/// Faces of one collection listed, at most.
const MAX_FACES: usize = 16;

fn build() -> Vec<FontEntry> {
    let mut out: Vec<FontEntry> = Vec::new();
    out.push(FontEntry {
        value: cadcraft_fonts::BUILTIN_FONT.to_string(),
        family: cadcraft_fonts::BUILTIN_FONT.to_string(),
        path: None,
        index: 0,
        lao: false,
        thai: false,
        shx: false,
    });
    for f in ttf::installed() {
        out.extend(entries_of(&f.name));
    }
    for name in cadcraft_fonts::shx::installed() {
        let value = format!("{name}.shx");
        out.push(FontEntry { family: value.clone(), value, path: None, index: 0, lao: false, thai: false, shx: true });
    }
    // One entry per family: the file with the shortest name (arial.ttf before arialbd.ttf).
    out.sort_by(|a, b| a.family.to_lowercase().cmp(&b.family.to_lowercase()).then(a.value.len().cmp(&b.value.len())).then(a.value.cmp(&b.value)));
    out.dedup_by(|b, a| a.family.eq_ignore_ascii_case(&b.family));
    out
}

/// The entries of one font file (or built-in font) `name`.
fn entries_of(name: &str) -> Vec<FontEntry> {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let plain = |family: String| FontEntry { value: name.to_string(), family, path: None, index: 0, lao: false, thai: false, shx: false };
    let Some(path) = ttf::installed_font_path(stem) else {
        // A built-in font: its faces come from the font table.
        return match ttf::find(stem) {
            Some(face) => {
                let family = face.family_name().unwrap_or_else(|| stem.to_string());
                vec![FontEntry { lao: face.has_glyph('ກ'), thai: face.has_glyph('ก'), ..plain(family) }]
            }
            None => vec![plain(stem.to_string())],
        };
    };
    let small = std::fs::metadata(&path).is_ok_and(|m| m.len() <= MAX_READ);
    let Some(bytes) = small.then(|| std::fs::read(&path).ok()).flatten() else {
        return vec![plain(stem.to_string())];
    };
    let faces = ttf::faces(&Arc::new(bytes));
    let many = faces.len() > 1;
    let mut v = Vec::new();
    for face in faces.iter().take(MAX_FACES) {
        let Some(family) = face.family_name().filter(|f| !f.trim().is_empty()) else { continue };
        let (_, index) = face.data();
        v.push(FontEntry {
            // A face of a collection is named by its family: the file name alone can't say which.
            value: if many { family.clone() } else { name.to_string() },
            family,
            path: Some(path.clone()),
            index,
            lao: face.has_glyph('ກ'),
            thai: face.has_glyph('ก'),
            shx: false,
        });
    }
    if v.is_empty() {
        v.push(plain(stem.to_string()));
    }
    v
}

/// The family of a style's font file `value` (`NotoSansLao-Regular.ttf` → `Noto Sans Lao`): from
/// the font list when it is ready, else read from the file itself. `None` for SHX fonts.
pub fn family_of(ctx: &egui::Context, value: &str) -> Option<String> {
    if value.to_ascii_lowercase().ends_with(".shx") {
        return None;
    }
    if let Some(e) = find(&fonts(ctx), value) {
        return (!e.shx).then(|| e.family.clone());
    }
    entries_of(value.trim()).into_iter().next().map(|e| e.family)
}

/// The entry a style's font `value` names: by file name, file stem or family.
pub fn find<'a>(list: &'a [FontEntry], value: &str) -> Option<&'a FontEntry> {
    let v = value.trim();
    let stem = |s: &str| s.rsplit_once('.').map_or(s, |(a, _)| a).to_ascii_lowercase();
    list.iter()
        .find(|e| e.value.eq_ignore_ascii_case(v))
        .or_else(|| list.iter().find(|e| e.family.eq_ignore_ascii_case(v)))
        .or_else(|| list.iter().find(|e| !e.shx && stem(&e.value) == stem(v)))
}

/// The name shown for a style font `value`.
pub fn shown_name(list: &[FontEntry], value: &str) -> String {
    let v = value.trim();
    if v.is_empty() {
        return cadcraft_fonts::BUILTIN_FONT.to_string();
    }
    find(list, v).map_or_else(|| v.to_string(), |e| e.family.clone())
}

// ---------- Previews ----------

/// Where a preview's letters come from.
#[derive(Clone)]
pub enum PreviewFont {
    /// A text style's font, as the drawing draws it (fallback fonts and all).
    Style { font: String, big_font: String, width_factor: f64, oblique_deg: f64 },
    /// One face of a font file.
    File(PathBuf, u32),
}

impl PreviewFont {
    fn key(&self) -> String {
        match self {
            PreviewFont::Style { font, big_font, width_factor, oblique_deg } => format!("s|{font}|{big_font}|{width_factor}|{oblique_deg}"),
            PreviewFont::File(p, i) => format!("f|{}|{i}", p.display()),
        }
    }
}

/// Textures kept, at most (the oldest go first).
const MAX_TEXTURES: usize = 600;
/// New textures made in one frame, at most; the rest come in the next frames.
const NEW_PER_FRAME: usize = 6;

#[derive(Default)]
struct Previews {
    map: HashMap<String, Option<TextureHandle>>,
    order: VecDeque<String>,
    frame: u64,
    made: usize,
}

fn previews() -> &'static Mutex<Previews> {
    static P: OnceLock<Mutex<Previews>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(Previews::default()))
}

/// `text` drawn in `font`, `px` points tall (the line box), as a white texture to tint; `None`
/// while it is waiting its turn or when the font can't draw it.
pub fn preview(ctx: &egui::Context, font: &PreviewFont, text: &str, px: f32) -> Option<TextureHandle> {
    let key = format!("{}|{text}|{px}", font.key());
    let mut p = previews().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(t) = p.map.get(&key) {
        return t.clone();
    }
    let frame = ctx.cumulative_frame_nr();
    if p.frame != frame {
        p.frame = frame;
        p.made = 0;
    }
    if p.made >= NEW_PER_FRAME {
        ctx.request_repaint();
        return None;
    }
    p.made += 1;
    let ppp = ctx.pixels_per_point();
    let tex =
        shape(font, text).and_then(|sh| rasterize(&sh, px * ppp)).map(|img| ctx.load_texture(format!("fontpick-{key}"), img, TextureOptions::LINEAR));
    p.map.insert(key.clone(), tex.clone());
    p.order.push_back(key);
    while p.order.len() > MAX_TEXTURES {
        if let Some(old) = p.order.pop_front() {
            p.map.remove(&old);
        }
    }
    tex
}

/// The cap height of preview text, as a share of the line box.
const CAP: f64 = 0.5;
/// The baseline, from the top of the line box, as a share of it.
const BASELINE: f64 = 0.74;
/// The widest preview, in pixels.
const MAX_WIDTH: f64 = 2400.0;

fn shape(font: &PreviewFont, text: &str) -> Option<Shaped> {
    match font {
        PreviewFont::Style { font, big_font, width_factor, oblique_deg } => {
            let tf = TextFont::resolve_style(font, big_font, false);
            let wf = if width_factor.is_finite() && *width_factor > 0.0 { *width_factor } else { 1.0 };
            Some(cadcraft_fonts::shape_line(&tf, text, 1.0, wf, oblique_deg.clamp(-85.0, 85.0).to_radians()))
        }
        PreviewFont::File(path, index) => {
            let ok = std::fs::metadata(path).is_ok_and(|m| m.len() <= MAX_READ);
            let bytes = ok.then(|| std::fs::read(path).ok()).flatten()?;
            let face = ttf::faces(&Arc::new(bytes)).into_iter().find(|f| f.data().1 == *index)?;
            ttf::shape(&face, text, 1.0, 1.0, 0.0)
        }
    }
}

/// Shaped text (cap height 1, baseline at y = 0) filled white on transparent, in a line box
/// `px` pixels tall.
fn rasterize(sh: &Shaped, px: f32) -> Option<ColorImage> {
    let px = f64::from(px).clamp(6.0, 400.0);
    let scale = px * CAP;
    let base = px * BASELINE;
    let pad = (px * 0.1).ceil();
    let max_x = sh.outlines().iter().flatten().map(|p| p.x).fold(sh.width, f64::max);
    let w = (max_x * scale + pad * 2.0).clamp(1.0, MAX_WIDTH).ceil() as u32;
    let h = px.ceil() as u32;
    let mut pm = tiny_skia::Pixmap::new(w, h)?;
    let paint = {
        let mut p = tiny_skia::Paint::default();
        p.set_color_rgba8(255, 255, 255, 255);
        p.anti_alias = true;
        p
    };
    let tr = |x: f64, y: f64| ((pad + x * scale) as f32, (base - y * scale) as f32);
    for glyph in &sh.glyphs {
        let mut pb = tiny_skia::PathBuilder::new();
        for c in glyph {
            let mut pts = c.iter();
            let Some(first) = pts.next() else { continue };
            let (x, y) = tr(first.x, first.y);
            pb.move_to(x, y);
            for q in pts {
                let (x, y) = tr(q.x, q.y);
                pb.line_to(x, y);
            }
            pb.close();
        }
        if let Some(path) = pb.finish() {
            pm.fill_path(&path, &paint, tiny_skia::FillRule::EvenOdd, tiny_skia::Transform::identity(), None);
        }
    }
    let stroke = tiny_skia::Stroke {
        width: (scale * 0.09).max(1.0) as f32,
        line_cap: tiny_skia::LineCap::Round,
        line_join: tiny_skia::LineJoin::Round,
        ..Default::default()
    };
    for s in &sh.strokes {
        let mut pb = tiny_skia::PathBuilder::new();
        let mut pts = s.iter();
        let Some(first) = pts.next() else { continue };
        let (x, y) = tr(first.x, first.y);
        pb.move_to(x, y);
        for q in pts {
            let (x, y) = tr(q.x, q.y);
            pb.line_to(x, y);
        }
        if let Some(path) = pb.finish() {
            pm.stroke_path(&path, &paint, &stroke, tiny_skia::Transform::identity(), None);
        }
    }
    let rgba: Vec<u8> = pm.data().chunks_exact(4).flat_map(|c| [255, 255, 255, c[3]]).collect();
    Some(ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba))
}

/// Paint texture `tex` in `rect` (its left, vertically centred), tinted `color`, at its own size
/// in points but no wider than `rect`.
pub fn paint_preview(ui: &egui::Ui, rect: egui::Rect, tex: &TextureHandle, color: Color32) {
    let ppp = ui.ctx().pixels_per_point();
    let size = tex.size_vec2() / ppp;
    let w = size.x.min(rect.width());
    let uv_w = if size.x > 0.0 { w / size.x } else { 1.0 };
    let r = egui::Rect::from_min_size(pos2(rect.left(), rect.center().y - size.y / 2.0), vec2(w, size.y));
    ui.painter().image(tex.id(), r, egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(uv_w, 1.0)), color);
}

/// A preview box: `text` in a text style's font, as the drawing draws it.
pub fn preview_box(ui: &mut egui::Ui, font: &PreviewFont, text: &str, height: f32) {
    let width = ui.available_width().max(120.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let v = ui.visuals();
    ui.painter().rect_filled(rect, 4.0, v.extreme_bg_color);
    ui.painter().rect_stroke(rect, 4.0, v.widgets.noninteractive.bg_stroke, egui::StrokeKind::Inside);
    let inner = rect.shrink2(vec2(8.0, 2.0));
    match preview(ui.ctx(), font, text, inner.height()) {
        Some(tex) => {
            // The whole sample, scaled down to fit the box's width.
            let size = tex.size_vec2() / ui.ctx().pixels_per_point();
            let k = if size.x > inner.width() { inner.width() / size.x } else { 1.0 };
            let r = egui::Rect::from_center_size(pos2(inner.left() + size.x * k / 2.0, inner.center().y), size * k);
            ui.painter().image(tex.id(), r, egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), v.text_color());
        }
        None => {
            ui.painter().text(inner.left_center(), egui::Align2::LEFT_CENTER, "…", egui::FontId::proportional(14.0), v.weak_text_color());
        }
    }
}

// ---------- The drop-down ----------

/// Row height of the list, in points.
const ROW: f32 = 26.0;

#[derive(Clone, Default)]
struct PickState {
    query: String,
    lao_only: bool,
    focused: bool,
}

/// A font drop-down showing `current` (a style font value). Typing in its search box filters the
/// list by family or file name; names are drawn in their own font. Returns the picked font's
/// value (what a text style stores).
pub fn font_combo(ui: &mut egui::Ui, id_salt: impl std::hash::Hash + std::fmt::Debug, current: &str, width: f32) -> Option<String> {
    let id = ui.make_persistent_id(("fontpick", id_salt));
    let list = fonts(ui.ctx());
    let shown = shown_name(&list, current);
    let mut picked = None;
    let r = egui::ComboBox::from_id_salt(id)
        .width(width)
        .height(420.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .selected_text(shown.clone())
        .show_ui(ui, |ui| {
            let mut st: PickState = ui.data(|d| d.get_temp(id)).unwrap_or_default();
            picked = list_ui(ui, &list, current, &mut st);
            ui.data_mut(|d| d.insert_temp(id, st));
        });
    if r.inner.is_none() {
        // Closed: the next opening starts with an empty search that has the keyboard.
        ui.data_mut(|d| d.remove::<PickState>(id));
    }
    let _ = r.response.accessible_name("Font").on_hover_text(format!("Font: {shown}"));
    picked
}

/// [`font_combo`] for MTEXT, whose font codes name a family (or an SHX file): returns the picked
/// font's family.
pub fn family_combo(ui: &mut egui::Ui, id_salt: impl std::hash::Hash + std::fmt::Debug, current: &str, width: f32) -> Option<String> {
    let picked = font_combo(ui, id_salt, current, width)?;
    let list = fonts(ui.ctx());
    Some(find(&list, &picked).filter(|e| !e.shx).map_or(picked, |e| e.family.clone()))
}

fn matches(e: &FontEntry, words: &[String], lao_only: bool) -> bool {
    if lao_only && !e.lao {
        return false;
    }
    let hay = format!("{} {}", e.family, e.value).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

fn list_ui(ui: &mut egui::Ui, list: &[FontEntry], current: &str, st: &mut PickState) -> Option<String> {
    ui.set_min_width(360.0);
    let search = ui.add(egui::TextEdit::singleline(&mut st.query).hint_text("Search fonts… / ຄົ້ນຫາຟອນ").desired_width(f32::INFINITY));
    if !st.focused {
        search.request_focus();
        st.focused = true;
    }
    ui.horizontal(|ui| {
        ui.checkbox(&mut st.lao_only, "Lao fonts only (ຟອນລາວ)");
        if loading() {
            ui.spinner();
            ui.label(RichText::new("Reading fonts…").weak());
        }
    });
    let words: Vec<String> = st.query.split_whitespace().map(str::to_lowercase).collect();
    let rows: Vec<&FontEntry> = list.iter().filter(|e| matches(e, &words, st.lao_only)).collect();
    ui.label(RichText::new(format!("{} fonts", rows.len())).weak().small());
    ui.separator();
    let mut picked = None;
    let enter = search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    if enter && let Some(first) = rows.first() {
        picked = Some(first.value.clone());
        ui.close();
    }
    let current_entry = find(list, current).map(|e| e.value.clone());
    egui::ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]).show_rows(ui, ROW, rows.len(), |ui, range| {
        for e in rows.get(range).unwrap_or_default() {
            let selected = current_entry.as_deref() == Some(e.value.as_str());
            if row(ui, e, selected).clicked() {
                picked = Some(e.value.clone());
                ui.close();
            }
        }
    });
    picked
}

/// One row: the family in its own font (its name in the interface font while that is drawn), the
/// file name, and Lao, Thai or SHX tags.
fn row(ui: &mut egui::Ui, e: &FontEntry, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
    let v = ui.visuals().clone();
    if selected {
        ui.painter().rect_filled(rect, 3.0, v.selection.bg_fill);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 3.0, v.widgets.hovered.weak_bg_fill);
    }
    let text_color = if selected { v.selection.stroke.color } else { v.text_color() };
    let mut tags: Vec<&str> = Vec::new();
    if e.lao {
        tags.push("ລາວ");
    }
    if e.thai {
        tags.push("ไทย");
    }
    if e.shx {
        tags.push("SHX");
    }
    let tag_text = tags.join("  ");
    let tag_w = if tag_text.is_empty() { 0.0 } else { 70.0 };
    let name_rect = egui::Rect::from_min_max(rect.min + vec2(6.0, 0.0), pos2(rect.right() - tag_w - 4.0, rect.bottom()));
    let own = e.path.as_ref().map(|p| PreviewFont::File(p.clone(), e.index));
    // Lao fonts show a few Lao letters after their name, which shows how they draw them.
    let label = if e.lao { format!("{}  ກຂຄ ສະບາຍດີ", e.family) } else { e.family.clone() };
    match own.and_then(|f| preview(ui.ctx(), &f, &label, ROW - 2.0)) {
        Some(tex) => paint_preview(ui, name_rect, &tex, text_color),
        None => {
            ui.painter().text(name_rect.left_center(), egui::Align2::LEFT_CENTER, &e.family, egui::FontId::proportional(14.0), text_color);
        }
    }
    if !tag_text.is_empty() {
        ui.painter().text(
            pos2(rect.right() - 4.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            tag_text,
            egui::FontId::proportional(12.0),
            v.weak_text_color(),
        );
    }
    resp.on_hover_text(format!("{}  ({})", e.family, e.value))
}
