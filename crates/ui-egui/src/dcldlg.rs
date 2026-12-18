//! DCL dialogs a LISP routine opens with `new_dialog` / `start_dialog`: the tile tree drawn as an
//! egui window. A press goes back to the routine ([`cadcraft_engine::Session::dcl_event`]), which
//! runs the tile's action; typing in an edit box only changes its value.

use cadcraft_engine::lisp::dcl::{CHAR_H, CHAR_W, DclEvent, Dialog, ImageOp, Tile};
use egui::{Color32, Pos2, Rect, Sense, Stroke, Vec2, vec2};

use crate::CadApp;

/// What a frame of the dialog asks for.
enum Ask {
    Press(String, Option<String>),
    Set(String, String),
    Cancel,
}

fn aci(c: i32, ui: &egui::Ui) -> Color32 {
    match c {
        -2 | -15 => ui.visuals().window_fill,
        -16 | -18 => ui.visuals().text_color(),
        -1 | -3 | -4 => ui.visuals().widgets.noninteractive.bg_fill,
        0..=255 => {
            let r = cadcraft_color::aci_rgb(c as u8);
            Color32::from_rgb(r.0, r.1, r.2)
        }
        _ => ui.visuals().text_color(),
    }
}

thread_local! {
    /// How much the dialog is shrunk this frame so that it fits on the screen (1.0: not at all).
    static SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

fn scale() -> f32 {
    SCALE.with(|s| s.get())
}

/// Points per DCL character cell, shrunk with the dialog.
fn cell(t: &Tile) -> (Option<f32>, Option<f32>) {
    let s = scale();
    let w = t.num("width").map(|w| (w * CHAR_W) as f32 * s);
    let h = t.num("height").map(|h| (h * CHAR_H) as f32 * s);
    (w, h)
}

/// The smallest the dialog is shrunk to; past that it scrolls.
const MIN_SCALE: f32 = 0.6;

pub fn show(app: &mut CadApp, ctx: &egui::Context) {
    let Some(d) = app.session.dcl_dialog().cloned() else { return };
    let mut asks: Vec<Ask> = Vec::new();
    let title = if d.root.label().is_empty() { d.name.clone() } else { d.root.label().to_string() };
    let id = egui::Id::unique(("dcl-dialog", d.name.clone()));
    let mut open = true;
    // The dialog fits on the screen: it is drawn smaller when its natural size (measured at full
    // size in an earlier frame) is taller or wider than the window, and scrolls past MIN_SCALE.
    // It can be moved by its title bar and is kept inside the window.
    let screen = ctx.content_rect();
    let room = vec2((screen.width() - 16.0).max(200.0), (screen.height() - 16.0).max(150.0));
    let natural_id = id.with("natural");
    let natural: Option<Vec2> = ctx.data(|m| m.get_temp(natural_id));
    let fit = natural.map_or(1.0, |n| (room.y / n.y).min(room.x / n.x));
    let s = fit.clamp(MIN_SCALE, 1.0);
    SCALE.with(|c| c.set(s));
    // Too big even shrunk: it scrolls instead of running off the screen.
    let scroll = fit < MIN_SCALE;
    // Wrapping text takes all the width it is given, so the width comes from the tiles' own.
    let width = (est_width(&d.root) as f32 * s + 24.0).clamp(160.0, room.x);
    let shown = egui::Window::new(title)
        .id(id)
        .collapsible(false)
        .resizable(false)
        .auto_sized()
        .max_width(width)
        .max_height(room.y)
        .vscroll(scroll)
        .constrain(true)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(screen.center())
        .open(&mut open)
        .show(ctx, |ui| {
            if s < 1.0 {
                let fs = s.max(0.8);
                for f in ui.style_mut().text_styles.values_mut() {
                    f.size *= fs;
                }
                ui.spacing_mut().button_padding *= fs;
                ui.spacing_mut().interact_size *= fs;
            }
            ui.spacing_mut().item_spacing = vec2(6.0, 4.0) * s;
            let r = ui
                .scope(|ui| {
                    children(ui, &d, &d.root, false, &mut asks);
                })
                .response
                .rect;
            r.size()
        });
    // The content's size at full scale, with room for the title bar and the frame.
    if let Some(size) = shown.and_then(|w| w.inner) {
        let n = vec2(size.x / s + 20.0, size.y / s + 48.0);
        if natural.is_none_or(|o| (o - n).length() > 4.0) {
            ctx.data_mut(|m| m.insert_temp(natural_id, n));
        }
    }
    if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        asks.push(Ask::Cancel);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Enter)) && !ctx.egui_wants_keyboard_input() {
        if let Some(k) = default_key(&d.root) {
            asks.push(Ask::Press(k, None));
        }
    }
    for a in asks {
        match a {
            Ask::Set(k, v) => app.session.dcl_set_value(&k, &v),
            Ask::Press(k, v) => {
                app.session.dcl_event(Some(DclEvent { key: k, value: v }));
                break;
            }
            Ask::Cancel => {
                app.session.dcl_event(None);
                break;
            }
        }
    }
    ctx.request_repaint();
}

/// A tile's width at full scale, in points: rows add their children up, columns take the widest;
/// a tile without a `width` is as wide as its label (and an edit box's field).
fn est_width(t: &Tile) -> f64 {
    let gap = 6.0;
    let own = t.num("width").map(|w| w * CHAR_W);
    let label = t.label().chars().count() as f64 * CHAR_W + 16.0;
    let kids: Vec<f64> = t.children.iter().map(est_width).collect();
    let inner = if t.kind.contains("row") || t.kind == "concatenation" {
        kids.iter().sum::<f64>() + gap * kids.len().saturating_sub(1) as f64
    } else {
        kids.iter().cloned().fold(0.0, f64::max)
    };
    let boxed = if t.kind.starts_with("boxed_") { 16.0 } else { 0.0 };
    let leaf = match t.kind.as_str() {
        "edit_box" => label + t.num("edit_width").map_or(80.0, |e| e * CHAR_W + 12.0),
        "popup_list" | "list_box" => label + 120.0,
        "image" | "image_button" => own.unwrap_or(40.0),
        _ if t.children.is_empty() => own.unwrap_or(label).max(if t.kind == "text" { 0.0 } else { label }),
        _ => 0.0,
    };
    own.unwrap_or(0.0).max(inner + boxed).max(leaf)
}

fn default_key(t: &Tile) -> Option<String> {
    if t.flag("is_default") {
        return t.key().map(String::from);
    }
    t.children.iter().find_map(default_key)
}

fn children(ui: &mut egui::Ui, d: &Dialog, t: &Tile, horizontal: bool, asks: &mut Vec<Ask>) {
    if horizontal {
        ui.horizontal_top(|ui| {
            for c in &t.children {
                tile(ui, d, c, asks);
            }
        });
    } else {
        // Edit boxes in a column line up: their labels take the width of the longest one.
        let lw =
            t.children.iter().filter(|c| c.kind == "edit_box" && !c.label().is_empty()).map(|c| text_width(ui, c.label())).fold(0.0f32, f32::max);
        ui.vertical(|ui| {
            for c in &t.children {
                if c.kind == "edit_box" && lw > 0.0 {
                    edit_box(ui, d, c, Some(lw), asks);
                } else if c.attr("alignment").is_some_and(|a| a.eq_ignore_ascii_case("centered"))
                    && !c.kind.contains("row")
                    && !c.kind.contains("column")
                {
                    ui.vertical_centered(|ui| tile(ui, d, c, asks));
                } else {
                    tile(ui, d, c, asks);
                }
            }
        });
    }
}

fn text_width(ui: &egui::Ui, s: &str) -> f32 {
    egui::WidgetText::from(s).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body).size().x
}

fn edit_box(ui: &mut egui::Ui, d: &Dialog, t: &Tile, label_w: Option<f32>, asks: &mut Vec<Ask>) {
    let key = t.key().unwrap_or("").to_string();
    ui.add_enabled_ui(enabled(d, t), |ui| {
        ui.horizontal(|ui| {
            if !t.label().is_empty() {
                match label_w {
                    Some(w) => {
                        ui.allocate_ui_with_layout(vec2(w, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.set_min_width(w);
                            ui.label(t.label());
                        });
                    }
                    None => {
                        ui.label(t.label());
                    }
                }
            }
            let mut v = d.value(&key);
            let ew = t.num("edit_width").map(|e| (e * CHAR_W + 12.0) as f32).unwrap_or(80.0) * scale();
            let r = ui.add(egui::TextEdit::singleline(&mut v).desired_width(ew));
            if r.changed() {
                asks.push(Ask::Set(key.clone(), v.clone()));
            }
            if r.lost_focus() && d.actions.contains_key(&key) {
                asks.push(Ask::Press(key.clone(), Some(v)));
            }
        });
    });
}

fn enabled(d: &Dialog, t: &Tile) -> bool {
    let key = t.key().unwrap_or("");
    d.modes.get(key) != Some(&1) && t.attr("is_enabled").is_none_or(|v| !v.eq_ignore_ascii_case("false"))
}

fn tile(ui: &mut egui::Ui, d: &Dialog, t: &Tile, asks: &mut Vec<Ask>) {
    let key = t.key().unwrap_or("").to_string();
    let (w, h) = cell(t);
    let en = enabled(d, t);
    ui.add_enabled_ui(en, |ui| match t.kind.as_str() {
        "row" | "radio_row" | "concatenation" => children(ui, d, t, true, asks),
        // A column is as wide as its tiles, so `alignment = centered` centres within it.
        "column" | "radio_column" | "paragraph" | "cluster" | "tile" => {
            let w = est_width(t) as f32 * scale();
            ui.allocate_ui_with_layout(vec2(w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.set_max_width(w);
                children(ui, d, t, false, asks)
            });
        }
        "boxed_row" | "boxed_column" | "boxed_radio_row" | "boxed_radio_column" => {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.vertical(|ui| {
                    if !t.label().is_empty() {
                        ui.strong(t.label());
                    }
                    children(ui, d, t, t.kind.ends_with("_row"), asks);
                });
            });
        }
        "text" | "text_part" | "errtile" => {
            let v = d.value(&key);
            let s = if v.is_empty() { t.label().to_string() } else { v };
            ui.add(egui::Label::new(s).wrap());
        }
        "button" => {
            let mut b = egui::Button::new(t.label());
            let size = vec2(w.unwrap_or(0.0), h.map(|h| h.max(20.0)).unwrap_or(0.0));
            let resp = if w.is_some() || h.is_some() {
                b = b.min_size(size);
                // Placed in its own rectangle, so its label stays centred whatever the row's alignment.
                let pad = ui.spacing().button_padding * 2.0;
                let need = vec2(text_width(ui, t.label()) + pad.x, ui.spacing().interact_size.y);
                let (rect, _) = ui.allocate_exact_size(size.max(need), Sense::hover());
                ui.put(rect, b)
            } else {
                ui.add(b)
            };
            if resp.clicked() {
                asks.push(Ask::Press(key.clone(), None));
            }
        }
        "image_button" | "image" => {
            let size = vec2(w.unwrap_or(40.0 * scale()), h.unwrap_or(26.0 * scale()));
            let sense = if t.kind == "image_button" { Sense::click() } else { Sense::hover() };
            let (rect, resp) = ui.allocate_exact_size(size, sense);
            let p = ui.painter_at(rect);
            if let Some(c) = t.num("color") {
                p.rect_filled(rect, 0.0, aci(c as i32, ui));
            }
            if let Some(ops) = d.images.get(&key) {
                paint(&p, rect, ops, ui, scale());
            }
            if resp.hovered() && t.kind == "image_button" {
                p.rect_stroke(rect, 0.0, Stroke::new(1.5, ui.visuals().selection.stroke.color), egui::StrokeKind::Inside);
            }
            if resp.clicked() {
                asks.push(Ask::Press(key.clone(), None));
            }
        }
        "edit_box" => edit_box(ui, d, t, None, asks),
        "toggle" => {
            let mut on = d.value(&key) == "1";
            if ui.checkbox(&mut on, t.label()).changed() {
                asks.push(Ask::Press(key.clone(), Some(if on { "1".into() } else { "0".into() })));
            }
        }
        "radio_button" => {
            if ui.radio(d.value(&key) == "1", t.label()).clicked() {
                asks.push(Ask::Press(key.clone(), Some("1".into())));
            }
        }
        "popup_list" | "list_box" => {
            let items = d.lists.get(&key).cloned().unwrap_or_default();
            let sel: usize = d.value(&key).split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
            ui.horizontal(|ui| {
                if !t.label().is_empty() {
                    ui.label(t.label());
                }
                if t.kind == "popup_list" {
                    let cur = items.get(sel).cloned().unwrap_or_default();
                    egui::ComboBox::from_id_salt(("dcl-list", key.clone())).selected_text(cur).show_ui(ui, |ui| {
                        for (i, it) in items.iter().enumerate() {
                            if ui.selectable_label(i == sel, it).clicked() {
                                asks.push(Ask::Press(key.clone(), Some(i.to_string())));
                            }
                        }
                    });
                } else {
                    egui::ScrollArea::vertical().id_salt(("dcl-lb", key.clone())).max_height(h.unwrap_or(120.0 * scale())).show(ui, |ui| {
                        for (i, it) in items.iter().enumerate() {
                            if ui.selectable_label(i == sel, it).clicked() {
                                asks.push(Ask::Press(key.clone(), Some(i.to_string())));
                            }
                        }
                    });
                }
            });
        }
        "slider" => {
            let lo = t.num("min_value").unwrap_or(0.0);
            let hi = t.num("max_value").unwrap_or(10000.0);
            let mut v: f64 = d.value(&key).parse().unwrap_or(lo);
            if ui.add(egui::Slider::new(&mut v, lo..=hi)).drag_stopped() {
                asks.push(Ask::Press(key.clone(), Some(format!("{}", v.round()))));
            }
        }
        "spacer" => {
            ui.add_space(h.unwrap_or(6.0));
        }
        _ => children(ui, d, t, false, asks),
    });
}

fn paint(p: &egui::Painter, rect: Rect, ops: &[ImageOp], ui: &egui::Ui, s: f32) {
    // Image coordinates are pixels from the tile's top-left corner, as dimx_tile/dimy_tile gave,
    // shrunk with the dialog.
    let at = |x: i32, y: i32| Pos2::new(rect.min.x + x as f32 * s, rect.min.y + y as f32 * s);
    for op in ops {
        match *op {
            ImageOp::Fill { x, y, w, h, color } => {
                p.rect_filled(Rect::from_min_size(at(x, y), Vec2::new(w as f32 * s, h as f32 * s)), 0.0, aci(color, ui));
            }
            ImageOp::Vector { x1, y1, x2, y2, color } => {
                p.line_segment([at(x1, y1) + vec2(0.5, 0.5), at(x2, y2) + vec2(0.5, 0.5)], Stroke::new(1.0, aci(color, ui)));
            }
        }
    }
}
