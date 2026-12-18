//! TABLETEXT: select table cells (click, window, whole row, column or table) and set the text
//! height of the selected cells, or scale it; rows and columns grow so the text still fits.

use cadcraft_doc::{Drawing, EntityKind, Handle, Table};
use cadcraft_geom::Vec2;
use serde_json::{Value, json};

use super::normalize;
use crate::cmd::{CommandSpec, bad};
use crate::{Accept, Input, Interactive, Prompt, Result, Session, Step};

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("tabletext", "Table Cell Text Height", run_tabletext)
            .params("{handle, cells?: [[row, col], ...] (default: every cell), height? | scale?, fit?: bool (default true)} → {cells, rowsGrown, colsGrown}")
            .alias(&["tth"])
            .interactive(|_| Ok(Box::new(TableTextM::default()))),
    ]
}

/// One selected cell: table, row, column (always a merge anchor).
type Cell = (Handle, usize, usize);

/// The merge anchor owning cell (r, c) of `t`.
fn anchor(t: &Table, r: usize, c: usize) -> (usize, usize) {
    for (ar, row) in t.cells.iter().enumerate().take(r + 1) {
        for (ac, cell) in row.iter().enumerate().take(c + 1) {
            if let Some((rs, cs)) = cell.merged
                && r < ar + rs.max(1) as usize
                && c < ac + cs.max(1) as usize
                && (rs > 1 || cs > 1)
            {
                return (ar, ac);
            }
        }
    }
    (r, c)
}

fn table_of(d: &Drawing, h: Handle) -> Option<&Table> {
    match d.entity(h).map(|e| &e.kind) {
        Some(EntityKind::Table(t)) => Some(t),
        _ => None,
    }
}

/// The boxes (min, max in the world) cell (r, c) of `t` takes, one per table part it is drawn in.
fn cell_boxes(t: &Table, r: usize, c: usize) -> Vec<(Vec2, Vec2)> {
    let size = |v: f64| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    let (rs, cs) = t.cells.get(r).and_then(|row| row.get(c)).and_then(|x| x.merged).map_or((1, 1), |(a, b)| (a.max(1) as usize, b.max(1) as usize));
    let x0: f64 = t.col_widths.iter().take(c).map(|w| size(*w)).sum();
    let x1: f64 = x0 + t.col_widths.iter().skip(c).take(cs).map(|w| size(*w)).sum::<f64>();
    let mut out = Vec::new();
    for part in t.parts() {
        let mut y = 0.0;
        let (mut top, mut bottom) = (None, None);
        for row in &part.rows {
            let h = size(t.row_heights.get(*row).copied().unwrap_or(0.0));
            if *row >= r && *row < r + rs {
                top.get_or_insert(y);
                bottom = Some(y + h);
            }
            y += h;
        }
        if let (Some(a), Some(b)) = (top, bottom) {
            out.push((Vec2::new(part.origin.x + x0, part.origin.y - b), Vec2::new(part.origin.x + x1, part.origin.y - a)));
        }
    }
    out
}

/// Every table cell (anchor) under `p` in the current space.
fn cell_under(s: &Session, p: Vec2) -> Option<Cell> {
    let d = s.doc().ok()?;
    let space = d.space(&s.space())?;
    for e in space.iter() {
        let EntityKind::Table(t) = &e.kind else { continue };
        if let Some((r, c)) = t.cell_at_point(p) {
            let (r, c) = anchor(t, r, c);
            return Some((e.handle, r, c));
        }
    }
    None
}

/// The cells (anchors) of every table in the current space that the window a–b touches.
fn cells_in_window(s: &Session, a: Vec2, b: Vec2) -> Vec<Cell> {
    let (lo, hi) = (Vec2::new(a.x.min(b.x), a.y.min(b.y)), Vec2::new(a.x.max(b.x), a.y.max(b.y)));
    let Ok(d) = s.doc() else { return Vec::new() };
    let Some(space) = d.space(&s.space()) else { return Vec::new() };
    let mut out = Vec::new();
    for e in space.iter() {
        let EntityKind::Table(t) = &e.kind else { continue };
        for r in 0..t.row_heights.len() {
            for c in 0..t.col_widths.len() {
                let (ar, ac) = anchor(t, r, c);
                if (ar, ac) != (r, c) {
                    continue;
                }
                if cell_boxes(t, r, c).iter().any(|(m, n)| m.x <= hi.x && n.x >= lo.x && m.y <= hi.y && n.y >= lo.y) {
                    out.push((e.handle, r, c));
                }
            }
        }
    }
    out
}

/// The unscaled text height cell (r, c) of `t` shows: its own, or its cell style's.
fn cell_height(d: &Drawing, t: &Table, r: usize, c: usize) -> f64 {
    let own = t.cells.get(r).and_then(|row| row.get(c)).and_then(|x| x.text_height).filter(|h| h.is_finite() && *h > 0.0);
    own.unwrap_or_else(|| cadcraft_render::table_style_of(d, t).cell_style(t.cell_style_name(r, c)).text_height)
}

/// Grow the rows and columns of `t` so the text of cells `which` fits: a column as wide as the
/// longest word plus its margins, a row as tall as the wrapped lines plus its margins. Returns
/// (rows grown, columns grown).
fn fit(d: &Drawing, t: &mut Table, which: &[(usize, usize)]) -> (usize, usize) {
    let st = cadcraft_render::table_style_of(d, t);
    let k = {
        let k = t.text_height / st.text_height;
        if k.is_finite() && k > 0.0 { k } else { 1.0 }
    };
    let span = |t: &Table, r: usize, c: usize| {
        t.cells.get(r).and_then(|row| row.get(c)).and_then(|x| x.merged).map_or((1, 1), |(a, b)| (a.max(1) as usize, b.max(1) as usize))
    };
    // Columns first (a wider column wraps less).
    let mut cols = 0;
    let g = cadcraft_render::table_geometry(d, t);
    let mut want_w = vec![0.0f64; t.col_widths.len()];
    for tx in g.texts.iter().filter(|x| which.contains(&(x.row, x.col))) {
        if span(t, tx.row, tx.col).1 > 1 || tx.col >= want_w.len() {
            continue;
        }
        let mh = st.cell_style(t.cell_style_name(tx.row, tx.col)).margin_h * k;
        let mut widest = 0.0f64;
        for word in tx.text.split_whitespace() {
            let one = cadcraft_render::TableText { text: word.to_string(), wrap_width: 0.0, ..tx.clone() };
            let lay = cadcraft_render::layout_table_text(d, &one);
            if !lay.bounds.is_empty() {
                widest = widest.max(lay.bounds.width());
            }
        }
        // Keep some air around big text, even when the style's margins are tiny.
        let w = widest * 1.04 + 2.0 * mh.max(0.3 * tx.height);
        if w.is_finite() && w > want_w[tx.col] {
            want_w[tx.col] = w;
        }
    }
    for (cw, w) in t.col_widths.iter_mut().zip(want_w) {
        if w > *cw {
            *cw = w;
            cols += 1;
        }
    }
    // Then rows, with the wrapping of the new widths.
    let mut rows = 0;
    let g = cadcraft_render::table_geometry(d, t);
    let mut want_h = vec![0.0f64; t.row_heights.len()];
    for tx in g.texts.iter().filter(|x| which.contains(&(x.row, x.col))) {
        if span(t, tx.row, tx.col).0 > 1 || tx.row >= want_h.len() {
            continue;
        }
        let lay = cadcraft_render::layout_table_text(d, tx);
        let n = lay.lines.len().max(1) as f64;
        let mv = st.cell_style(t.cell_style_name(tx.row, tx.col)).margin_v * k;
        let h = tx.height * (1.0 + (n - 1.0) * 5.0 / 3.0) + 2.0 * mv.max(0.3 * tx.height);
        if h.is_finite() && h > want_h[tx.row] {
            want_h[tx.row] = h;
        }
    }
    for (rh, h) in t.row_heights.iter_mut().zip(want_h) {
        if h > *rh {
            *rh = h;
            rows += 1;
        }
    }
    (rows, cols)
}

/// How the new heights are given.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Size {
    Height(f64),
    Scale(f64),
}

/// Set the text height of `cells` (grouped by table) and fit the tables; returns (cells changed,
/// rows grown, columns grown).
fn apply(s: &mut Session, cells: &[Cell], size: Size, grow: bool) -> Result<(usize, usize, usize)> {
    let mut tables: Vec<Handle> = cells.iter().map(|c| c.0).collect();
    tables.sort_by_key(|h| h.0);
    tables.dedup();
    let (mut n, mut rows, mut cols) = (0, 0, 0);
    for h in tables {
        let d = s.doc()?;
        let Some(t0) = table_of(d, h) else { continue };
        let mut t = t0.clone();
        normalize(&mut t);
        let which: Vec<(usize, usize)> = cells.iter().filter(|c| c.0 == h).map(|c| (c.1, c.2)).collect();
        for (r, c) in &which {
            let new = match size {
                Size::Height(v) => v,
                Size::Scale(f) => cell_height(d, &t, *r, *c) * f,
            };
            if !(new.is_finite() && new > 0.0) {
                continue;
            }
            if let Some(cell) = t.cells.get_mut(*r).and_then(|row| row.get_mut(*c)) {
                cell.text_height = Some(new);
                n += 1;
            }
        }
        if grow {
            let (a, b) = fit(d, &mut t, &which);
            rows += a;
            cols += b;
        }
        s.doc_mut()?.modify_entity(h, |e| e.kind = EntityKind::Table(t))?;
    }
    if n > 0 {
        s.touch();
    }
    Ok((n, rows, cols))
}

fn run_tabletext(s: &mut Session, p: &Value) -> Result<Value> {
    let h = super::table_handle(s, p, "tabletext")?;
    let t = table_of(s.doc()?, h).cloned().ok_or_else(|| bad("tabletext", "object is not a table"))?;
    let mut cells: Vec<Cell> = Vec::new();
    match p.get("cells").and_then(Value::as_array) {
        Some(list) => {
            for v in list {
                let rc = v.as_array().and_then(|a| Some((a.first()?.as_u64()? as usize, a.get(1)?.as_u64()? as usize)));
                let Some((r, c)) = rc else { return Err(bad("tabletext", format!("`cells`: {v} is not [row, col]"))) };
                if r >= t.row_heights.len() || c >= t.col_widths.len() {
                    return Err(bad("tabletext", format!("cell ({r}, {c}) is outside the table")));
                }
                let (r, c) = anchor(&t, r, c);
                if !cells.contains(&(h, r, c)) {
                    cells.push((h, r, c));
                }
            }
        }
        None => {
            for r in 0..t.row_heights.len() {
                for c in 0..t.col_widths.len() {
                    if anchor(&t, r, c) == (r, c) {
                        cells.push((h, r, c));
                    }
                }
            }
        }
    }
    let size = match (p.get("height").and_then(Value::as_f64), p.get("scale").and_then(Value::as_f64)) {
        (Some(v), _) if v.is_finite() && v > 0.0 => Size::Height(v),
        (_, Some(f)) if f.is_finite() && f > 0.0 => Size::Scale(f),
        _ => return Err(bad("tabletext", "give `height` or `scale` (a positive number)")),
    };
    let grow = p.get("fit").and_then(Value::as_bool).unwrap_or(true);
    let (n, rows, cols) = apply(s, &cells, size, grow)?;
    Ok(json!({ "handle": h.hex(), "cells": n, "rowsGrown": rows, "colsGrown": cols }))
}

/// What the next pick does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Pick {
    #[default]
    Cell,
    Row,
    Column,
    All,
    Window,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Stage {
    #[default]
    Select,
    Height,
    Scale,
}

const SELECT_KW: &[&str] = &["Row", "Column", "All", "Window", "Undo"];

/// TABLETEXT at the command line.
#[derive(Default)]
struct TableTextM {
    cells: Vec<Cell>,
    /// The cells each pick added, for Undo.
    picks: Vec<Vec<Cell>>,
    pick: Pick,
    corner: Option<Vec2>,
    stage: Stage,
}

impl TableTextM {
    /// Add `found` (a click on a selected single cell takes it away again).
    fn add(&mut self, s: &mut Session, found: Vec<Cell>, toggle: bool) {
        if found.is_empty() {
            s.echo("No table cell there.");
            return;
        }
        if toggle && found.len() == 1 && self.cells.contains(&found[0]) {
            self.cells.retain(|c| *c != found[0]);
            self.picks.push(Vec::new());
            return;
        }
        let new: Vec<Cell> = found.into_iter().filter(|c| !self.cells.contains(c)).collect();
        self.cells.extend(new.iter().copied());
        self.picks.push(new);
    }
    fn current(&self, s: &Session) -> String {
        let Ok(d) = s.doc() else { return String::new() };
        let hs: Vec<f64> = self.cells.iter().filter_map(|(h, r, c)| table_of(d, *h).map(|t| cell_height(d, t, *r, *c))).collect();
        match hs.first() {
            Some(f) if hs.iter().all(|h| (h - f).abs() <= 1e-9 * f.abs().max(1.0)) => {
                let t = format!("{f:.4}");
                t.trim_end_matches('0').trim_end_matches('.').to_string()
            }
            _ => String::new(),
        }
    }
}

impl Interactive for TableTextM {
    fn name(&self) -> &'static str {
        "TABLETEXT"
    }
    fn prompt(&self, s: &Session) -> Prompt {
        match self.stage {
            Stage::Select => {
                if let Some(c) = self.corner {
                    return Prompt::new("Specify opposite corner", Accept::POINT).corner(c);
                }
                let msg = match self.pick {
                    Pick::Row => "Pick a cell of the row".to_string(),
                    Pick::Column => "Pick a cell of the column".to_string(),
                    Pick::All => "Pick a cell of the table".to_string(),
                    Pick::Window => "Specify first corner".to_string(),
                    Pick::Cell if self.cells.is_empty() => "Pick table cells (click a cell, or two corners around cells)".to_string(),
                    Pick::Cell => format!("{} cell(s) selected. Pick more cells, Enter when done", self.cells.len()),
                };
                if self.pick == Pick::Cell { Prompt::new(msg, Accept::POINT).kw(SELECT_KW) } else { Prompt::new(msg, Accept::POINT) }
            }
            Stage::Height => {
                let p = Prompt::new(format!("Text height for {} cell(s)", self.cells.len()), Accept::POINT_OR_NUMBER).kw(&["Scale"]);
                let cur = self.current(s);
                if cur.is_empty() { p } else { p.default(cur) }
            }
            Stage::Scale => Prompt::new("Scale factor for the text (2 = twice as big)", Accept::NUMBER).default("2"),
        }
    }
    fn preview(&self, s: &Session, _cursor: Vec2) -> Vec<EntityKind> {
        // The selected cells, outlined with a cross, so the user sees what is picked.
        let Ok(d) = s.doc() else { return Vec::new() };
        let mut out = Vec::new();
        for (h, r, c) in self.cells.iter().take(5000) {
            let Some(t) = table_of(d, *h) else { continue };
            for (a, b) in cell_boxes(t, *r, *c) {
                let m = (b - a) * 0.03;
                let (a, b) = (a + m, b - m);
                let pts = [a, Vec2::new(b.x, a.y), b, Vec2::new(a.x, b.y)];
                for i in 0..4 {
                    out.push(EntityKind::Line(cadcraft_doc::Line { a: pts[i].to3(0.0), b: pts[(i + 1) % 4].to3(0.0) }));
                }
                out.push(EntityKind::Line(cadcraft_doc::Line { a: pts[0].to3(0.0), b: pts[2].to3(0.0) }));
                out.push(EntityKind::Line(cadcraft_doc::Line { a: pts[1].to3(0.0), b: pts[3].to3(0.0) }));
            }
        }
        out
    }
    fn input(&mut self, s: &mut Session, i: Input) -> Result<Step> {
        if matches!(i, Input::Cancel) {
            return Ok(Step::Cancel);
        }
        match self.stage {
            Stage::Select => {
                let kw = match &i {
                    Input::Keyword(t) | Input::Text(t) => {
                        self.prompt(s).match_keyword(t).or_else(|| (!t.trim().is_empty()).then(|| t.trim().to_string()))
                    }
                    _ => None,
                };
                if let Some(k) = kw {
                    match k.to_ascii_lowercase().as_str() {
                        "row" => self.pick = Pick::Row,
                        "column" => self.pick = Pick::Column,
                        "all" => self.pick = Pick::All,
                        "window" => self.pick = Pick::Window,
                        "undo" => match self.picks.pop() {
                            Some(last) => self.cells.retain(|c| !last.contains(c)),
                            None => s.echo("Nothing to undo."),
                        },
                        _ => s.echo("Invalid option keyword."),
                    }
                    return Ok(Step::Continue);
                }
                match i {
                    Input::Point(p) => {
                        if let Some(a) = self.corner.take() {
                            let found = cells_in_window(s, a, p);
                            self.add(s, found, false);
                            self.pick = Pick::Cell;
                            return Ok(Step::Continue);
                        }
                        if self.pick == Pick::Window {
                            self.corner = Some(p);
                            return Ok(Step::Continue);
                        }
                        let Some((h, r, c)) = cell_under(s, p) else {
                            if self.pick == Pick::Cell {
                                // A click beside the table starts a window, as in AutoCAD.
                                self.corner = Some(p);
                            } else {
                                s.echo("No table cell there.");
                            }
                            return Ok(Step::Continue);
                        };
                        let d = s.doc()?;
                        let Some(t) = table_of(d, h) else { return Ok(Step::Continue) };
                        let (nr, nc) = (t.row_heights.len(), t.col_widths.len());
                        let mut found = Vec::new();
                        for rr in 0..nr {
                            for cc in 0..nc {
                                let take = match self.pick {
                                    Pick::Row => rr == r,
                                    Pick::Column => cc == c,
                                    Pick::All => true,
                                    _ => rr == r && cc == c,
                                };
                                if take && anchor(t, rr, cc) == (rr, cc) && !found.contains(&(h, rr, cc)) {
                                    found.push((h, rr, cc));
                                }
                            }
                        }
                        let toggle = self.pick == Pick::Cell;
                        self.add(s, found, toggle);
                        self.pick = Pick::Cell;
                        Ok(Step::Continue)
                    }
                    Input::Enter => {
                        if self.corner.is_some() || self.pick != Pick::Cell {
                            self.corner = None;
                            self.pick = Pick::Cell;
                            return Ok(Step::Continue);
                        }
                        if self.cells.is_empty() {
                            return Ok(Step::Cancel);
                        }
                        self.stage = Stage::Height;
                        Ok(Step::Continue)
                    }
                    _ => Ok(Step::Continue),
                }
            }
            Stage::Height => {
                let size = match i {
                    Input::Enter => {
                        let cur = self.current(s);
                        match crate::cmd::machines::number(&cur) {
                            Some(v) => Size::Height(v),
                            None => return Ok(Step::Done),
                        }
                    }
                    Input::Keyword(t) | Input::Text(t) => {
                        if self.prompt(s).match_keyword(&t).is_some_and(|k| k.eq_ignore_ascii_case("scale")) {
                            self.stage = Stage::Scale;
                            return Ok(Step::Continue);
                        }
                        let t = t.trim();
                        // "2x" or "x2": a scale factor typed at the height prompt.
                        let factor = t.strip_suffix(['x', 'X']).or_else(|| t.strip_prefix(['x', 'X'])).and_then(crate::cmd::machines::number);
                        match (factor, crate::cmd::machines::number(t)) {
                            (Some(f), _) if f.is_finite() && f > 0.0 => Size::Scale(f),
                            (_, Some(v)) if v.is_finite() && v > 0.0 => Size::Height(v),
                            _ => {
                                s.echo("Requires a positive number, or Scale.");
                                return Ok(Step::Continue);
                            }
                        }
                    }
                    _ => return Ok(Step::Continue),
                };
                self.finish(s, size)
            }
            Stage::Scale => {
                let f = match i {
                    Input::Enter => 2.0,
                    Input::Keyword(t) | Input::Text(t) => match crate::cmd::machines::number(t.trim()) {
                        Some(f) if f.is_finite() && f > 0.0 => f,
                        _ => {
                            s.echo("Requires a positive number.");
                            return Ok(Step::Continue);
                        }
                    },
                    _ => return Ok(Step::Continue),
                };
                self.finish(s, Size::Scale(f))
            }
        }
    }
}

impl TableTextM {
    fn finish(&mut self, s: &mut Session, size: Size) -> Result<Step> {
        let (n, rows, cols) = apply(s, &self.cells, size, true)?;
        let mut msg = format!("Text height changed in {n} cell(s).");
        if rows + cols > 0 {
            msg.push_str(&format!(" To fit the text, {rows} row(s) and {cols} column(s) were made bigger."));
        }
        s.echo(msg);
        Ok(Step::Done)
    }
}
