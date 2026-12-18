//! The Tool Sets' Buttons tab: a button for every command a loaded LISP program asks for in
//! `*CC-BUTTONS*` (in its own groups, with its labels, tooltips and icons), one for each of the
//! drawing's other LISP commands, and Load Application. A click runs the command as if typed.

use std::collections::HashMap;

use cadcraft_engine::lisp::button_command_name;
use egui::{Rect, Sense, Stroke, TextureHandle, pos2, vec2};

use crate::CadApp;
use crate::icons::{self, Icon};
use crate::theme::Tokens;

/// The tab's name (Tool Sets' `toolset_tab`).
pub const TAB: &str = "Buttons";
/// The group of the drawing's LISP commands that no button names.
const OTHER_GROUP: &str = "LISP Commands";
/// The group of the app's own buttons.
const PROGRAM_GROUP: &str = "Program";
/// Height of one button.
const ROW_H: f32 = 28.0;
/// Side of a button's icon.
const ICON: f32 = 18.0;

struct Row {
    label: String,
    command: String,
    tip: String,
    icon: Option<String>,
}

/// The groups the tab shows, in order: the LISP program's own, its other commands, Program.
fn groups(app: &CadApp) -> Vec<(String, Vec<Row>)> {
    let buttons = app.session.lisp_buttons();
    let named: Vec<String> = buttons.iter().map(|b| button_command_name(&b.command)).collect();
    let mut out: Vec<(String, Vec<Row>)> = Vec::new();
    for b in buttons {
        let row = Row { label: b.label, command: b.command, tip: b.tip, icon: b.icon };
        match out.iter_mut().find(|(g, _)| *g == b.group) {
            Some((_, rows)) => rows.push(row),
            None => out.push((b.group, vec![row])),
        }
    }
    let others: Vec<Row> = app
        .session
        .lisp_commands()
        .into_iter()
        .filter(|c| !named.contains(&c.to_ascii_lowercase()))
        .map(|c| Row { label: c.clone(), command: c, tip: String::new(), icon: None })
        .collect();
    if !others.is_empty() {
        out.push((OTHER_GROUP.into(), others));
    }
    out.push((
        PROGRAM_GROUP.into(),
        vec![Row { label: crate::i18n::t("Load Application...").to_string(), command: "appload".into(), tip: "APPLOAD".into(), icon: None }],
    ));
    out
}

/// Whether `command`'s first word starts something: a command, alias, LISP command or UI command.
fn known(app: &CadApp, command: &str) -> bool {
    let name = button_command_name(command);
    !name.is_empty() && (app.session.names_a_command(&name) || crate::menus::is_ui_command(&name))
}

/// Run a button's command line as typed: a name alone starts it (ending a command that runs); a
/// name with inputs (`ZOOM E`) goes to the command line after the running command is cancelled.
pub fn run(app: &mut CadApp, command: &str) {
    app.cmd.buffer.clear();
    if command.split_whitespace().nth(1).is_none() {
        app.start(command.trim());
    } else {
        if app.session.running.is_some() {
            app.session.cancel();
        }
        app.cmdline(command.trim());
    }
}

/// Show Tool Sets on the Buttons tab.
fn open(app: &mut CadApp) {
    if !app.ui.show_toolsets {
        let _ = app.run("ui.toggle.toolsets", serde_json::json!({ "on": true }));
    }
    app.ui.toolset_tab = TAB.into();
}

/// BUTTONS typed (or BTN) shows the tab; JSON calls run the engine's command, which lists them.
pub fn route(app: &mut CadApp, id: &str, params: &serde_json::Value) -> Option<Result<serde_json::Value, String>> {
    if !params.is_null() || cadcraft_engine::cmd::resolve_alias(id) != "buttons" {
        return None;
    }
    open(app);
    Some(Ok(serde_json::json!({ "message": crate::i18n::t("Tool Sets: Buttons tab") })))
}

/// The first time the active drawing's LISP asks for buttons (a program that sets
/// `*CC-BUTTONS*` was loaded), Tool Sets open on the Buttons tab.
pub fn reveal(app: &mut CadApp) {
    let has = !app.session.lisp_buttons().is_empty();
    if has && !app.ui.lisp_buttons_seen {
        open(app);
    }
    app.ui.lisp_buttons_seen = has;
}

/// The tab's body inside `body`.
pub(super) fn tab(app: &mut CadApp, ui: &mut egui::Ui, body: Rect) {
    let t = Tokens::get();
    let groups = groups(app);
    let only_program = groups.len() == 1;
    let mut clicked: Option<String> = None;
    let mut toggle_group: Option<String> = None;
    ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
        egui::ScrollArea::vertical().id_salt("ts_buttons").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            if only_program {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(crate::i18n::t("Load a LISP file (.lsp): its commands show here as buttons.")).color(t.text_dim),
                        )
                        .wrap(),
                    );
                });
                ui.add_space(8.0);
            }
            for (name, rows) in &groups {
                let key = format!("buttons:{name}");
                let collapsed = app.ui.collapsed_groups.iter().any(|g| *g == key);
                let (hr, hresp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
                let pp = ui.painter();
                icons::paint(
                    pp,
                    Rect::from_center_size(pos2(hr.left() + 11.0, hr.center().y), vec2(11.0, 11.0)),
                    if collapsed { Icon::ChevronRight } else { Icon::ChevronDown },
                    false,
                );
                let title = if name == OTHER_GROUP || name == PROGRAM_GROUP { crate::i18n::t(name).to_string() } else { name.clone() };
                pp.text(pos2(hr.left() + 22.0, hr.center().y), egui::Align2::LEFT_CENTER, &title, egui::FontId::proportional(12.5), t.text);
                icons::describe_control(ui, &hresp, &title, Some(!collapsed), false);
                if hresp.clicked() {
                    toggle_group = Some(key);
                }
                if !collapsed {
                    ui.add_space(3.0);
                    for row in rows {
                        if button(ui, row, known(app, &row.command)).clicked() {
                            clicked = Some(row.command.clone());
                        }
                        ui.add_space(3.0);
                    }
                    ui.add_space(4.0);
                }
                let (sr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                ui.painter().hline(sr.x_range().shrink(6.0), sr.center().y, Stroke::new(1.0, t.border));
            }
        });
    });
    if let Some(g) = toggle_group {
        if let Some(i) = app.ui.collapsed_groups.iter().position(|x| *x == g) {
            app.ui.collapsed_groups.remove(i);
        } else {
            app.ui.collapsed_groups.push(g);
        }
    }
    if let Some(c) = clicked {
        run(app, &c);
    }
}

/// One button: its icon (if any) and its label on one line, cut with … when too long; the tooltip
/// names the command. A command that is not there (its LISP not loaded) is greyed out.
fn button(ui: &mut egui::Ui, row: &Row, enabled: bool) -> egui::Response {
    let t = Tokens::get();
    let width = (ui.available_width() - 12.0).max(40.0);
    let (outer, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let r = Rect::from_min_size(pos2(outer.left() + 6.0, outer.top()), vec2(width, ROW_H));
    let resp = ui.interact(r, ui.scope_id().with(("ts_button", &row.label, &row.command)), if enabled { Sense::click() } else { Sense::hover() });
    let p = ui.painter();
    let fill = if enabled && resp.hovered() { t.control_hover } else { t.control };
    p.rect_filled(r, 4.0, fill);
    p.rect_stroke(r, 4.0, Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
    let mut x = r.left() + 7.0;
    if let Some(tex) = row.icon.as_deref().and_then(|b64| icon_texture(ui.ctx(), b64)) {
        let ir = Rect::from_center_size(pos2(x + ICON / 2.0, r.center().y), vec2(ICON, ICON));
        let tint = if enabled { egui::Color32::WHITE } else { egui::Color32::from_white_alpha(110) };
        p.image(tex.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
        x += ICON + 7.0;
    }
    let color = if enabled { t.text } else { t.text_dim };
    let mut job = egui::text::LayoutJob::simple_singleline(row.label.clone(), egui::FontId::proportional(13.0), color);
    job.wrap =
        egui::text::TextWrapping { max_width: (r.right() - 6.0 - x).max(10.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let galley = ui.painter().layout_job(job);
    p.galley(pos2(x, r.center().y - galley.size().y / 2.0), galley, color);
    icons::describe_control(ui, &resp, &row.label, None, false);
    let name = button_command_name(&row.command).to_ascii_uppercase();
    let mut tip = if row.tip.is_empty() || row.tip.eq_ignore_ascii_case(&name) { name.clone() } else { format!("{name}: {}", row.tip) };
    if row.label != name && !row.label.eq_ignore_ascii_case(&name) {
        tip = format!("{}\n{tip}", row.label);
    }
    if !enabled {
        tip.push_str(&format!("\n{}", crate::i18n::t("Not loaded")));
    }
    resp.on_hover_text(tip)
}

/// The texture of a base64 BMP (or PNG) icon, decoded once per context; `None` if it isn't one.
fn icon_texture(ctx: &egui::Context, b64: &str) -> Option<TextureHandle> {
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        b64.hash(&mut h);
        h.finish()
    };
    let id = egui::Id::unique("cadcraft::button_icons");
    if let Some(found) = ctx.data(|d| d.get_temp::<HashMap<u64, Option<TextureHandle>>>(id).and_then(|m| m.get(&key).cloned())) {
        return found;
    }
    let tex = decode(b64).map(|img| ctx.load_texture(format!("button-icon-{key:x}"), img, egui::TextureOptions::LINEAR));
    ctx.data_mut(|d| {
        let map = d.get_temp_mut_or_default::<HashMap<u64, Option<TextureHandle>>>(id);
        if map.len() < 512 {
            map.insert(key, tex.clone());
        }
    });
    tex
}

/// A base64 image (BMP, PNG…) as egui pixels, at most 256 px a side.
fn decode(b64: &str) -> Option<egui::ColorImage> {
    let bytes = cadcraft_engine::cmd::file::base64_decode(b64.trim())?;
    let img = image::load_from_memory(&bytes).ok()?;
    if img.width() == 0 || img.height() == 0 || img.width() > 256 || img.height() > 256 {
        return None;
    }
    let rgba = img.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x1 24-bit BMP: red, blue.
    const BMP: &str = "Qk0+AAAAAAAAADYAAAAoAAAAAgAAAAEAAAABABgAAAAAAAgAAADEDgAAxA4AAAAAAAAAAAAAAAD//wAAAAA=";

    #[test]
    fn bmp_icons_decode() {
        let img = decode(BMP).expect("a BMP");
        assert_eq!(img.size, [2, 1]);
        assert!(decode("not base64 !").is_none());
        assert!(decode("aGVsbG8=").is_none(), "not an image");
    }
}
