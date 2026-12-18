//! Visual LISP's ActiveX layer, the part drawing routines use most: the application, the
//! document, model space, the block collection and block definitions, entities (lines, texts,
//! tables), the TABLE object's cell methods, `vlax-ldata-…` and the object and command reactors
//! (`vlr-…`).
//!
//! Objects are plain values ([`Vla`]) naming what they stand for; every call looks the object up
//! in the drawing, so an erased object gives "Automation Error" as in AutoCAD. Variants are the
//! values themselves (`vlax-make-variant` returns its value), so `vlax-variant-value` gives it
//! back. Reactors are kept with the drawing's symbols; the session fires them when it is idle
//! ([`Session::vla_reactors`]): `:vlr-modified` for each watched object a command changed, then
//! `:vlr-commandEnded` / `:vlr-commandCancelled`.

use std::collections::HashMap;
use std::sync::Arc;

use cadcraft_doc::{CellBlock, Drawing, Entity, EntityKind, Handle, Table, TableCell};
use cadcraft_geom::Vec3;

use super::eval::{Ctx, Flow};
use super::value::{Builtin, BuiltinKind, Sym, Value};
use super::{Env, LispError};
use crate::Session;

/// An ActiveX object or a reactor.
#[derive(Clone, Debug, PartialEq)]
pub enum Vla {
    App,
    Doc,
    Model,
    Blocks,
    /// A block definition, by its name in the drawing.
    Block(Arc<str>),
    /// An entity of model or paper space.
    Ent(Handle),
    /// An entity of a block definition.
    BlockEnt(Arc<str>, Handle),
    /// A reactor: its number, and whether it is an object reactor (else a command reactor).
    Reactor(u32, bool),
    /// An object of another program (Excel and the like), reached through COM on Windows.
    Com(Arc<super::com::ComObj>),
}

impl Vla {
    pub fn type_name(&self) -> &'static str {
        match self {
            Vla::Reactor(_, true) => "VLR-OBJECT-REACTOR",
            Vla::Reactor(_, false) => "VLR-COMMAND-REACTOR",
            _ => "VLA-OBJECT",
        }
    }

    pub fn printed(&self) -> String {
        match self {
            Vla::Reactor(n, true) => format!("#<VLR-Object-Reactor {n}>"),
            Vla::Reactor(n, false) => format!("#<VLR-Command-Reactor {n}>"),
            Vla::App => "#<VLA-OBJECT IAcadApplication 0000000000000001>".into(),
            Vla::Doc => "#<VLA-OBJECT IAcadDocument 0000000000000002>".into(),
            Vla::Model => "#<VLA-OBJECT IAcadModelSpace 0000000000000003>".into(),
            Vla::Blocks => "#<VLA-OBJECT IAcadBlocks 0000000000000004>".into(),
            Vla::Block(n) => format!("#<VLA-OBJECT IAcadBlock {n}>"),
            Vla::Ent(h) | Vla::BlockEnt(_, h) => format!("#<VLA-OBJECT IAcadEntity {:016x}>", h.0),
            Vla::Com(c) => c.printed(),
        }
    }
}

/// A reactor made by `vlr-object-reactor` or `vlr-command-reactor`.
#[derive(Clone, Debug)]
pub struct Reactor {
    pub id: u32,
    pub object: bool,
    pub owners: Vec<Handle>,
    pub data: Value,
    /// (event name in upper case, callback)
    pub events: Vec<(String, Value)>,
    pub enabled: bool,
}

/// The ActiveX state of one drawing's LISP environment.
#[derive(Clone, Debug, Default)]
pub struct VlaState {
    /// Objects handed out by `vla-get-objectid`: an id is `ID_BASE` plus the index.
    ids: Vec<Vla>,
    /// `SetCellFormat` precision of table cells.
    formats: HashMap<(Handle, usize, usize), usize>,
    /// Cell margins asked of tables (`HorzCellMargin`, `VertCellMargin`), for fitting rows.
    margins: HashMap<Handle, (Option<f64>, Option<f64>)>,
    pub reactors: Vec<Reactor>,
    next_reactor: u32,
    /// What watched objects were when the reactors last looked.
    snap: HashMap<Handle, Option<Arc<Entity>>>,
    /// (drawing revision, commands ended, LISP runs) when the reactors last looked.
    seen: Option<(u64, u64, u64)>,
}

const ID_BASE: i32 = 0x2000_0000;

type R = Result<Value, LispError>;

fn automation(msg: impl std::fmt::Display) -> LispError {
    LispError::new(format!("Automation Error. {msg}"))
}

fn unknown(name: &str) -> LispError {
    LispError::new(format!("ActiveX Server returned the error: unknown name: {name}"))
}

fn too_few() -> LispError {
    super::builtins::args_err(true)
}

fn obj(v: &Value) -> Result<Vla, LispError> {
    match v {
        Value::Vla(o) => Ok((**o).clone()),
        other => Err(LispError::bad_arg("VLA-OBJECT", other)),
    }
}

fn val(o: Vla) -> Value {
    Value::Vla(Arc::new(o))
}

/// A COM object of another program as a LISP value.
pub(crate) fn com_value(o: super::com::ComObj) -> Value {
    val(Vla::Com(Arc::new(o)))
}

fn arg(a: &[Value], i: usize) -> Result<&Value, LispError> {
    a.get(i).ok_or_else(too_few)
}

fn num(a: &[Value], i: usize) -> Result<f64, LispError> {
    let v = arg(a, i)?;
    v.as_number().filter(|x| x.is_finite()).ok_or_else(|| LispError::bad_arg("numberp", v))
}

fn index(a: &[Value], i: usize) -> Result<usize, LispError> {
    let x = num(a, i)?;
    if x < 0.0 || x > 1e7 {
        return Err(automation("Invalid index"));
    }
    Ok(x as usize)
}

fn text(a: &[Value], i: usize) -> Result<String, LispError> {
    match arg(a, i)? {
        Value::Str(s) => Ok(s.to_string()),
        Value::Nil => Ok(String::new()),
        Value::Int(n) => Ok(n.to_string()),
        Value::Real(r) => Ok(fmt_num(*r, None)),
        other => Err(LispError::bad_arg("stringp", other)),
    }
}

/// `:vlax-true`, `T`, a non-zero number: true; `:vlax-false`, nil, 0: false.
fn truth(v: &Value) -> bool {
    match v {
        Value::Nil => false,
        Value::Sym(s) => !s.name().eq_ignore_ascii_case(":VLAX-FALSE"),
        Value::Int(0) => false,
        Value::Real(r) => *r != 0.0,
        _ => true,
    }
}

fn point(a: &[Value], i: usize) -> Result<Vec3, LispError> {
    let v = arg(a, i)?;
    let p = v.as_point().ok_or_else(|| LispError::bad_arg("VLA-POINT", v))?;
    let p = Vec3::new(p[0], p[1], p[2]);
    if p.is_finite() { Ok(p) } else { Err(LispError::bad_arg("VLA-POINT", v)) }
}

fn point_value(p: Vec3) -> Value {
    Value::list(vec![Value::Real(p.x), Value::Real(p.y), Value::Real(p.z)])
}

/// A property or method name given as a symbol or a string.
fn name_of(v: &Value) -> Result<String, LispError> {
    match v {
        Value::Sym(s) => Ok(s.name().to_ascii_uppercase()),
        Value::Str(s) => Ok(s.to_ascii_uppercase()),
        other => Err(LispError::bad_arg("symbolp", other)),
    }
}

fn doc<'a>(ctx: &'a Ctx<'_>) -> Result<&'a Drawing, LispError> {
    ctx.s.doc().map_err(|e| LispError::new(e.to_string()))
}

fn doc_mut<'a>(ctx: &'a mut Ctx<'_>) -> Result<&'a mut Drawing, LispError> {
    ctx.s.doc_mut().map_err(|e| LispError::new(e.to_string()))
}

/// A number as a table cell shows it: `prec` decimals, or as few as it needs.
pub(crate) fn fmt_num(v: f64, prec: Option<usize>) -> String {
    let s = match prec {
        Some(p) => format!("{:.*}", p.min(12), v),
        None if v.fract() == 0.0 && v.abs() < 1e15 => format!("{}", v as i64),
        None => {
            let s = format!("{v:.8}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        }
    };
    // No "-0" / "-0.00".
    if s.starts_with('-') && s[1..].chars().all(|c| c == '0' || c == '.') { s[1..].to_string() } else { s }
}

/// The real name of block `name` (block names are case-insensitive).
fn block_key(d: &Drawing, name: &str) -> Option<String> {
    d.blocks.keys().find(|k| k.eq_ignore_ascii_case(name)).cloned()
}

/// The entity an object stands for.
fn entity(d: &Drawing, o: &Vla) -> Option<Arc<Entity>> {
    match o {
        Vla::Ent(h) => d.entity(*h).cloned(),
        Vla::BlockEnt(b, h) => d.block(b)?.entities.get(*h).cloned(),
        _ => None,
    }
}

fn entity_of(ctx: &Ctx<'_>, o: &Vla) -> Result<Arc<Entity>, LispError> {
    entity(doc(ctx)?, o).ok_or_else(|| automation("Object was erased"))
}

/// Change the entity an object stands for.
fn modify(ctx: &mut Ctx<'_>, o: &Vla, f: impl FnOnce(&mut Entity)) -> Result<(), LispError> {
    let d = doc_mut(ctx)?;
    let ok = match o {
        Vla::Ent(h) => d.entity(*h).is_some() && d.modify_entity(*h, f).is_ok(),
        Vla::BlockEnt(b, h) => match d.blocks.get_mut(&**b) {
            Some(blk) => Arc::make_mut(blk).entities.modify(*h, f),
            None => false,
        },
        _ => return Err(automation("No such property on this object")),
    };
    if !ok {
        return Err(automation("Object was erased"));
    }
    ctx.s.touch();
    Ok(())
}

// ---------------------------------------------------------------- tables

fn table_of(ctx: &Ctx<'_>, o: &Vla) -> Result<(Handle, Table), LispError> {
    let Vla::Ent(h) = o else { return Err(automation("Not a table")) };
    let e = entity_of(ctx, o)?;
    match &e.kind {
        EntityKind::Table(t) => {
            let mut t = t.clone();
            crate::cmd::table::normalize(&mut t);
            Ok((*h, t))
        }
        _ => Err(automation("Not a table")),
    }
}

/// Change a table: its cells recalculate their formulas after `f`.
fn with_table<T>(ctx: &mut Ctx<'_>, o: &Vla, f: impl FnOnce(&mut Table, &mut VlaState) -> Result<T, LispError>) -> Result<T, LispError> {
    let (h, mut t) = table_of(ctx, o)?;
    let out = f(&mut t, &mut ctx.env.vla)?;
    let d = doc(ctx)?;
    let st = cadcraft_render::table_style_of(d, &t);
    crate::cmd::table::formula::recalc(&mut t, &st);
    doc_mut(ctx)?.modify_entity(h, |e| e.kind = EntityKind::Table(t)).map_err(|e| LispError::new(e.to_string()))?;
    ctx.s.touch();
    Ok(out)
}

fn cell_mut(t: &mut Table, r: usize, c: usize) -> Result<&mut TableCell, LispError> {
    t.cells.get_mut(r).and_then(|row| row.get_mut(c)).ok_or_else(|| automation("Invalid index"))
}

fn cell(t: &Table, r: usize, c: usize) -> Result<&TableCell, LispError> {
    t.cells.get(r).and_then(|row| row.get(c)).ok_or_else(|| automation("Invalid index"))
}

/// Grow the rows whose text needs more height than they have, as AutoCAD does.
fn fit_rows(d: &Drawing, t: &mut Table, margin_v: Option<f64>) {
    let g = cadcraft_render::table_geometry(d, t);
    let st = cadcraft_render::table_style_of(d, t);
    let k = {
        let k = t.text_height / st.text_height;
        if k.is_finite() && k > 0.0 { k } else { 1.0 }
    };
    let mut need = vec![0.0f64; t.row_heights.len()];
    for tx in &g.texts {
        let spans = t.cells.get(tx.row).and_then(|r| r.get(tx.col)).and_then(|c| c.merged).map_or(1, |m| m.0.max(1));
        if spans > 1 || tx.row >= need.len() {
            continue;
        }
        let lay = cadcraft_render::layout_table_text(d, tx);
        let n = lay.lines.len().max(1) as f64;
        let mv = margin_v.unwrap_or_else(|| st.cell_style(t.cell_style_name(tx.row, tx.col)).margin_v * k);
        let h = tx.height * (1.0 + (n - 1.0) * 5.0 / 3.0) + 2.0 * mv;
        if h.is_finite() && h > need[tx.row] {
            need[tx.row] = h;
        }
    }
    for (rh, n) in t.row_heights.iter_mut().zip(need) {
        if n > *rh {
            *rh = n;
        }
    }
}

fn refit(ctx: &mut Ctx<'_>, o: &Vla) -> Result<(), LispError> {
    let (h, mut t) = table_of(ctx, o)?;
    let mv = ctx.env.vla.margins.get(&h).and_then(|m| m.1);
    let before = t.row_heights.clone();
    fit_rows(doc(ctx)?, &mut t, mv);
    if t.row_heights != before {
        doc_mut(ctx)?.modify_entity(h, |e| e.kind = EntityKind::Table(t)).map_err(|e| LispError::new(e.to_string()))?;
        ctx.s.touch();
    }
    Ok(())
}

fn add_table(ctx: &mut Ctx<'_>, a: &[Value]) -> R {
    let ins = point(a, 0)?;
    let nr = index(a, 1)?.clamp(1, 2000);
    let nc = index(a, 2)?.clamp(1, 500);
    let rh = num(a, 3)?;
    let cw = num(a, 4)?;
    if rh <= 0.0 || cw <= 0.0 {
        return Err(automation("Invalid argument"));
    }
    let st = {
        let d = doc(ctx)?;
        let cur = d.header.str("CTABLESTYLE", "Standard");
        d.table_styles.iter().find(|t| t.name.eq_ignore_ascii_case(&cur)).or(d.table_styles.first()).cloned().unwrap_or_default()
    };
    let mut cells = vec![vec![TableCell::default(); nc]; nr];
    if nc > 1 {
        cells[0][0].merged = Some((1, nc as u32));
    }
    let t = Table {
        insert: ins,
        col_widths: vec![cw; nc],
        row_heights: vec![rh; nr],
        cells,
        style: st.name.clone(),
        text_height: st.text_height,
        title: nr > 1,
        header: nr > 2,
        ..Table::default()
    };
    let common = ctx.s.current_common();
    let d = doc_mut(ctx)?;
    d.ensure_layer(&common.layer);
    let h = d.add(&cadcraft_doc::Space::Model, common, EntityKind::Table(t)).map_err(|e| LispError::new(e.to_string()))?;
    ctx.s.touch();
    Ok(val(Vla::Ent(h)))
}

/// A table method; `None` when `name` is none.
fn table_method(ctx: &mut Ctx<'_>, o: &Vla, name: &str, a: &[Value]) -> Option<R> {
    let r = match name {
        "SETTEXT" => (|| {
            let (r, c, s) = (index(a, 0)?, index(a, 1)?, text(a, 2)?);
            with_table(ctx, o, |t, _| {
                let cl = cell_mut(t, r, c)?;
                if s.trim_start().starts_with('=') && crate::cmd::table::formula::check(s.trim()).is_ok() {
                    cl.formula = Some(s.trim().to_string());
                } else {
                    cl.formula = None;
                    cl.text = s;
                }
                cl.block = None;
                Ok(Value::Nil)
            })
        })(),
        "GETTEXT" | "GETTEXTSTRING" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let (_, t) = table_of(ctx, o)?;
            Ok(Value::str(&cell(&t, r, c)?.text))
        })(),
        "SETVALUE" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let v = arg(a, 2)?.clone();
            let h = match o {
                Vla::Ent(h) => *h,
                _ => Handle(0),
            };
            let prec = ctx.env.vla.formats.get(&(h, r, c)).copied();
            let s = match &v {
                Value::Int(n) => match prec {
                    Some(p) => fmt_num(f64::from(*n), Some(p)),
                    None => n.to_string(),
                },
                Value::Real(x) => fmt_num(*x, prec),
                Value::Str(s) => s.to_string(),
                Value::Nil => String::new(),
                other => return Err(LispError::bad_arg("variantp", other)),
            };
            with_table(ctx, o, |t, _| {
                let cl = cell_mut(t, r, c)?;
                cl.formula = None;
                cl.block = None;
                cl.text = s;
                Ok(Value::Nil)
            })
        })(),
        "GETVALUE" | "GETCELLVALUE" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let (_, t) = table_of(ctx, o)?;
            let s = cell(&t, r, c)?.text.clone();
            let trimmed = s.trim().replace(',', "");
            Ok(match trimmed.parse::<f64>() {
                Ok(x) if x.is_finite() && !trimmed.is_empty() => Value::Real(x),
                _ if s.is_empty() => Value::Nil,
                _ => Value::str(&s),
            })
        })(),
        "SETCELLFORMAT" => (|| {
            let (r, c, f) = (index(a, 0)?, index(a, 1)?, text(a, 2)?);
            let prec = f.to_ascii_lowercase().split("%pr").nth(1).and_then(|x| {
                let d: String = x.chars().take_while(|ch| ch.is_ascii_digit()).collect();
                d.parse::<usize>().ok()
            });
            let h = match o {
                Vla::Ent(h) => *h,
                _ => Handle(0),
            };
            if let Some(p) = prec {
                ctx.env.vla.formats.insert((h, r, c), p.min(12));
            }
            with_table(ctx, o, |t, _| {
                let cl = cell_mut(t, r, c)?;
                if let (Some(p), None) = (prec, &cl.formula)
                    && let Ok(x) = cl.text.trim().parse::<f64>()
                    && x.is_finite()
                {
                    cl.text = fmt_num(x, Some(p.min(12)));
                }
                Ok(Value::Nil)
            })
        })(),
        "GETCELLFORMAT" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let h = match o {
                Vla::Ent(h) => *h,
                _ => Handle(0),
            };
            Ok(Value::str(&ctx.env.vla.formats.get(&(h, r, c)).map(|p| format!("%lu2%pr{p}")).unwrap_or_default()))
        })(),
        "SETFORMULA" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let f = text(a, if a.len() > 3 { 3 } else { 2 })?;
            let f = f.trim().to_string();
            let f = if f.starts_with('=') { f } else { format!("={f}") };
            crate::cmd::table::formula::check(&f).map_err(|e| automation(format!("{e}: {f}")))?;
            with_table(ctx, o, |t, _| {
                let cl = cell_mut(t, r, c)?;
                cl.formula = Some(f);
                cl.block = None;
                Ok(Value::Nil)
            })
        })(),
        "GETFORMULA" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let (_, t) = table_of(ctx, o)?;
            Ok(Value::str(cell(&t, r, c)?.formula.as_deref().unwrap_or("")))
        })(),
        "SETCELLTEXTHEIGHT" => (|| {
            let (r, c, h) = (index(a, 0)?, index(a, 1)?, num(a, 2)?);
            if h <= 0.0 {
                return Err(automation("Invalid argument"));
            }
            with_table(ctx, o, |t, _| {
                cell_mut(t, r, c)?.text_height = Some(h);
                Ok(Value::Nil)
            })
        })(),
        "GETCELLTEXTHEIGHT" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let (_, t) = table_of(ctx, o)?;
            let st = cadcraft_render::table_style_of(doc(ctx)?, &t);
            let h = cell(&t, r, c)?.text_height.unwrap_or_else(|| st.cell_style(t.cell_style_name(r, c)).text_height);
            Ok(Value::Real(h))
        })(),
        "SETCELLALIGNMENT" => (|| {
            let (r, c, al) = (index(a, 0)?, index(a, 1)?, index(a, 2)?);
            if !(1..=9).contains(&al) {
                return Err(automation("Invalid argument"));
            }
            with_table(ctx, o, |t, _| {
                cell_mut(t, r, c)?.align = Some(al as u8);
                Ok(Value::Nil)
            })
        })(),
        "GETCELLALIGNMENT" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let (_, t) = table_of(ctx, o)?;
            let st = cadcraft_render::table_style_of(doc(ctx)?, &t);
            let al = cell(&t, r, c)?.align.unwrap_or_else(|| st.cell_style(t.cell_style_name(r, c)).align);
            Ok(Value::Int(i32::from(al)))
        })(),
        "SETROWHEIGHT" => (|| {
            let (r, h) = (index(a, 0)?, num(a, 1)?);
            if h <= 0.0 {
                return Err(automation("Invalid argument"));
            }
            with_table(ctx, o, |t, _| {
                *t.row_heights.get_mut(r).ok_or_else(|| automation("Invalid index"))? = h;
                Ok(Value::Nil)
            })
        })(),
        "GETROWHEIGHT" => (|| {
            let r = index(a, 0)?;
            let (_, t) = table_of(ctx, o)?;
            Ok(Value::Real(*t.row_heights.get(r).ok_or_else(|| automation("Invalid index"))?))
        })(),
        "SETCOLUMNWIDTH" => (|| {
            let (c, w) = (index(a, 0)?, num(a, 1)?);
            if w <= 0.0 {
                return Err(automation("Invalid argument"));
            }
            with_table(ctx, o, |t, _| {
                *t.col_widths.get_mut(c).ok_or_else(|| automation("Invalid index"))? = w;
                Ok(Value::Nil)
            })
        })(),
        "GETCOLUMNWIDTH" => (|| {
            let c = index(a, 0)?;
            let (_, t) = table_of(ctx, o)?;
            Ok(Value::Real(*t.col_widths.get(c).ok_or_else(|| automation("Invalid index"))?))
        })(),
        "SETBLOCKTABLERECORDID" | "SETBLOCKTABLERECORDID32" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let id = num(a, 2)? as i64;
            let fit = a.get(3).is_some_and(truth);
            let name = match usize::try_from(id - i64::from(ID_BASE)).ok().and_then(|i| ctx.env.vla.ids.get(i)) {
                Some(Vla::Block(n)) => n.to_string(),
                _ => return Err(automation("Invalid object id")),
            };
            with_table(ctx, o, |t, _| {
                let cl = cell_mut(t, r, c)?;
                cl.block = Some(CellBlock { name, scale: if fit { 0.0 } else { 1.0 } });
                cl.text.clear();
                cl.formula = None;
                Ok(Value::Nil)
            })
        })(),
        "GETBLOCKTABLERECORDID" | "GETBLOCKTABLERECORDID32" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let (_, t) = table_of(ctx, o)?;
            match &cell(&t, r, c)?.block {
                Some(b) => Ok(Value::Int(object_id(&mut ctx.env.vla, Vla::Block(Arc::from(b.name.as_str()))))),
                None => Ok(Value::Int(0)),
            }
        })(),
        "SETBLOCKSCALE" => (|| {
            let (r, c, s) = (index(a, 0)?, index(a, 1)?, num(a, 2)?);
            if s <= 0.0 {
                return Err(automation("Invalid argument"));
            }
            with_table(ctx, o, |t, _| {
                match &mut cell_mut(t, r, c)?.block {
                    Some(b) => b.scale = s,
                    None => return Err(automation("The cell holds no block")),
                }
                Ok(Value::Nil)
            })
        })(),
        "GETBLOCKSCALE" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let (_, t) = table_of(ctx, o)?;
            Ok(Value::Real(cell(&t, r, c)?.block.as_ref().map_or(1.0, |b| if b.scale > 0.0 { b.scale } else { 1.0 })))
        })(),
        "SETAUTOSCALE" => (|| {
            let (r, c) = (index(a, 0)?, index(a, 1)?);
            let on = a.get(2).is_some_and(truth);
            with_table(ctx, o, |t, _| {
                if let Some(b) = &mut cell_mut(t, r, c)?.block {
                    if on {
                        b.scale = 0.0;
                    } else if b.scale <= 0.0 {
                        b.scale = 1.0;
                    }
                }
                Ok(Value::Nil)
            })
        })(),
        "INSERTROWS" => (|| {
            let (r, h, n) = (index(a, 0)?, num(a, 1)?, index(a, 2)?.min(2000));
            let Vla::Ent(th) = o else { return Err(automation("Not a table")) };
            for _ in 0..n {
                crate::cmd::table::run_insert_row(ctx.s, &serde_json::json!({ "handle": th.hex(), "row": r, "height": h }))
                    .map_err(|e| automation(e.to_string()))?;
            }
            ctx.s.touch();
            Ok(Value::Nil)
        })(),
        "DELETEROWS" => (|| {
            let (r, n) = (index(a, 0)?, index(a, 1)?.min(2000));
            let Vla::Ent(th) = o else { return Err(automation("Not a table")) };
            for _ in 0..n {
                crate::cmd::table::run_delete_row(ctx.s, &serde_json::json!({ "handle": th.hex(), "row": r }))
                    .map_err(|e| automation(e.to_string()))?;
            }
            ctx.s.touch();
            Ok(Value::Nil)
        })(),
        "MERGECELLS" => (|| {
            let (r0, r1, c0, c1) = (index(a, 0)?, index(a, 1)?, index(a, 2)?, index(a, 3)?);
            if r1 < r0 || c1 < c0 {
                return Err(automation("Invalid argument"));
            }
            with_table(ctx, o, |t, _| {
                cell_mut(t, r0, c0)?.merged = Some(((r1 - r0 + 1) as u32, (c1 - c0 + 1) as u32));
                Ok(Value::Nil)
            })
        })(),
        "UNMERGECELLS" => (|| {
            let (r0, c0) = (index(a, 0)?, index(a, 2)?);
            with_table(ctx, o, |t, _| {
                cell_mut(t, r0, c0)?.merged = None;
                Ok(Value::Nil)
            })
        })(),
        "RECOMPUTETABLEBLOCK" | "GENERATELAYOUT" => refit(ctx, o).map(|_| Value::Nil),
        _ => return None,
    };
    Some(r)
}

// ---------------------------------------------------------------- properties and methods

fn object_id(st: &mut VlaState, o: Vla) -> i32 {
    let i = match st.ids.iter().position(|x| *x == o) {
        Some(i) => i,
        None => {
            st.ids.push(o);
            st.ids.len() - 1
        }
    };
    ID_BASE.saturating_add(i32::try_from(i).unwrap_or(i32::MAX - ID_BASE))
}

fn object_name(kind: &EntityKind) -> &'static str {
    match kind {
        EntityKind::Line(_) => "AcDbLine",
        EntityKind::Text(_) => "AcDbText",
        EntityKind::MText(_) => "AcDbMText",
        EntityKind::Table(_) => "AcDbTable",
        EntityKind::Insert(_) => "AcDbBlockReference",
        EntityKind::Circle(_) => "AcDbCircle",
        EntityKind::Arc(_) => "AcDbArc",
        EntityKind::LwPolyline(_) => "AcDbPolyline",
        _ => "AcDbEntity",
    }
}

fn get(ctx: &mut Ctx<'_>, o: &Vla, prop: &str, a: &[Value]) -> R {
    if let Vla::Com(c) = o {
        return super::com::call(c, prop, super::com::Call::Get, a);
    }
    match (o, prop) {
        (_, "APPLICATION") => Ok(val(Vla::App)),
        (Vla::App, "ACTIVEDOCUMENT") | (_, "DOCUMENT") => Ok(val(Vla::Doc)),
        (Vla::Doc, "MODELSPACE") => Ok(val(Vla::Model)),
        (Vla::Doc, "BLOCKS") => Ok(val(Vla::Blocks)),
        (Vla::Doc, "NAME") => Ok(Value::str(&ctx.s.state().map(|s| s.title.clone()).unwrap_or_else(|_| "Drawing1.dwg".into()))),
        (Vla::Doc | Vla::App, "ACTIVELAYOUT" | "LAYOUTS" | "MENUGROUPS" | "PAPERSPACE") => Err(unknown(prop)),
        (Vla::Block(n), "NAME") => Ok(Value::str(n)),
        (Vla::Model, "NAME") => Ok(Value::str("*Model_Space")),
        (Vla::Blocks, "COUNT") => Ok(Value::Int(i32::try_from(doc(ctx)?.blocks.len()).unwrap_or(i32::MAX))),
        (Vla::Block(n), "COUNT") => Ok(Value::Int(doc(ctx)?.block(n).map_or(0, |b| i32::try_from(b.entities.len()).unwrap_or(i32::MAX)))),
        (Vla::Model, "COUNT") => Ok(Value::Int(i32::try_from(doc(ctx)?.model.len()).unwrap_or(i32::MAX))),
        (_, "OBJECTID" | "OBJECTID32") => {
            if matches!(o, Vla::Ent(_) | Vla::BlockEnt(..)) {
                entity_of(ctx, o)?;
            }
            Ok(Value::Int(object_id(&mut ctx.env.vla, o.clone())))
        }
        (Vla::Ent(h) | Vla::BlockEnt(_, h), "HANDLE") => {
            entity_of(ctx, o)?;
            Ok(Value::str(&h.hex()))
        }
        (Vla::Block(_), "OBJECTNAME") => Ok(Value::str("AcDbBlockTableRecord")),
        (Vla::Ent(_) | Vla::BlockEnt(..), _) => {
            let e = entity_of(ctx, o)?;
            match (prop, &e.kind) {
                ("OBJECTNAME", k) => Ok(Value::str(object_name(k))),
                ("LAYER", _) => Ok(Value::str(&e.common.layer)),
                ("COLOR", _) => Ok(Value::Int(i32::from(e.common.color.to_aci()))),
                ("ROWS", EntityKind::Table(t)) => Ok(Value::Int(i32::try_from(t.row_heights.len()).unwrap_or(i32::MAX))),
                ("COLUMNS", EntityKind::Table(t)) => Ok(Value::Int(i32::try_from(t.col_widths.len()).unwrap_or(i32::MAX))),
                ("INSERTIONPOINT", EntityKind::Table(t)) => Ok(point_value(t.insert)),
                ("INSERTIONPOINT", EntityKind::Text(t)) => Ok(point_value(t.insert)),
                ("TEXTALIGNMENTPOINT", EntityKind::Text(t)) => Ok(point_value(t.align_pt.unwrap_or(t.insert))),
                ("TEXTSTRING", EntityKind::Text(t)) => Ok(Value::str(&t.value)),
                ("HEIGHT", EntityKind::Text(t)) => Ok(Value::Real(t.height)),
                ("STARTPOINT", EntityKind::Line(l)) => Ok(point_value(l.a)),
                ("ENDPOINT", EntityKind::Line(l)) => Ok(point_value(l.b)),
                ("ITEM", _) => Err(unknown(prop)),
                _ => {
                    let _ = a;
                    Err(unknown(prop))
                }
            }
        }
        _ => Err(unknown(prop)),
    }
}

/// AutoCAD's acAlignment… values as CADCraft's text justification.
fn text_alignment(v: i64) -> Option<(cadcraft_doc::HAlign, cadcraft_doc::VAlign)> {
    use cadcraft_doc::{HAlign as H, VAlign as V};
    Some(match v {
        0 => (H::Left, V::Baseline),
        1 => (H::Center, V::Baseline),
        2 => (H::Right, V::Baseline),
        3 => (H::Aligned, V::Baseline),
        4 => (H::Middle, V::Baseline),
        5 => (H::Fit, V::Baseline),
        6 => (H::Left, V::Top),
        7 => (H::Center, V::Top),
        8 => (H::Right, V::Top),
        9 => (H::Left, V::Middle),
        10 => (H::Center, V::Middle),
        11 => (H::Right, V::Middle),
        12 => (H::Left, V::Bottom),
        13 => (H::Center, V::Bottom),
        14 => (H::Right, V::Bottom),
        _ => return None,
    })
}

fn put(ctx: &mut Ctx<'_>, o: &Vla, prop: &str, a: &[Value]) -> R {
    if let Vla::Com(c) = o {
        super::com::call(c, prop, super::com::Call::Put, a)?;
        return Ok(Value::Nil);
    }
    let v = arg(a, 0)?.clone();
    match prop {
        "LAYER" => {
            let name = text(a, 0)?;
            if name.trim().is_empty() {
                return Err(automation("Invalid layer name"));
            }
            doc_mut(ctx)?.ensure_layer(&name);
            modify(ctx, o, |e| e.common.layer = name)?;
        }
        "COLOR" => {
            let c = num(a, 0)? as i64;
            if !(0..=256).contains(&c) {
                return Err(automation("Invalid color"));
            }
            modify(ctx, o, |e| e.common.color = cadcraft_color::Color::from_aci(c as i16))?;
        }
        "ALIGNMENT" => {
            let (h, vv) = text_alignment(num(a, 0)? as i64).ok_or_else(|| automation("Invalid argument"))?;
            modify(ctx, o, |e| {
                if let EntityKind::Text(t) = &mut e.kind {
                    t.halign = h;
                    t.valign = vv;
                    if !(h == cadcraft_doc::HAlign::Left && vv == cadcraft_doc::VAlign::Baseline) && t.align_pt.is_none() {
                        t.align_pt = Some(t.insert);
                    }
                }
            })?;
        }
        "TEXTALIGNMENTPOINT" => {
            let p = point(a, 0)?;
            modify(ctx, o, |e| {
                if let EntityKind::Text(t) = &mut e.kind {
                    t.align_pt = Some(p);
                }
            })?;
        }
        "INSERTIONPOINT" => {
            let p = point(a, 0)?;
            modify(ctx, o, |e| match &mut e.kind {
                EntityKind::Text(t) => t.insert = p,
                EntityKind::Table(t) => t.insert = p,
                _ => {}
            })?;
        }
        "TEXTSTRING" => {
            let s = text(a, 0)?;
            modify(ctx, o, |e| {
                if let EntityKind::Text(t) = &mut e.kind {
                    t.value = s;
                }
            })?;
        }
        "HEIGHT" => {
            let h = num(a, 0)?;
            if h <= 0.0 {
                return Err(automation("Invalid argument"));
            }
            modify(ctx, o, |e| {
                if let EntityKind::Text(t) = &mut e.kind {
                    t.height = h;
                }
            })?;
        }
        "HORZCELLMARGIN" | "VERTCELLMARGIN" => {
            let (h, _) = table_of(ctx, o)?;
            let m = num(a, 0)?;
            let e = ctx.env.vla.margins.entry(h).or_default();
            if prop == "HORZCELLMARGIN" {
                e.0 = Some(m);
            } else {
                e.1 = Some(m);
            }
        }
        "REGENERATETABLESUPPRESSED" => {
            table_of(ctx, o)?;
            if !truth(&v) {
                refit(ctx, o)?;
            }
        }
        _ => return Err(unknown(prop)),
    }
    Ok(Value::Nil)
}

/// Add an entity to model space or to a block definition.
fn add_to(ctx: &mut Ctx<'_>, owner: &Vla, kind: EntityKind) -> R {
    let common = ctx.s.current_common();
    let d = doc_mut(ctx)?;
    d.ensure_layer(&common.layer);
    let out = match owner {
        Vla::Model => {
            let h = d.add(&cadcraft_doc::Space::Model, common, kind).map_err(|e| LispError::new(e.to_string()))?;
            Vla::Ent(h)
        }
        Vla::Block(n) => {
            let h = d.new_handle();
            let blk = d.blocks.get_mut(&**n).ok_or_else(|| automation("Object was erased"))?;
            let mut e = Entity::new(h, kind);
            e.common = common;
            Arc::make_mut(blk).entities.push(e);
            Vla::BlockEnt(n.clone(), h)
        }
        _ => return Err(automation("No such method on this object")),
    };
    ctx.env.block_next = None;
    ctx.s.touch();
    Ok(val(out))
}

fn method(ctx: &mut Ctx<'_>, o: &Vla, name: &str, a: &[Value]) -> R {
    if let Vla::Com(c) = o {
        return super::com::call(c, name, super::com::Call::Method, a);
    }
    if matches!(o, Vla::Ent(_))
        && let Some(r) = table_method(ctx, o, name, a)
    {
        return r;
    }
    match (o, name) {
        (Vla::Blocks, "ITEM") => match arg(a, 0)? {
            Value::Str(s) => match block_key(doc(ctx)?, s) {
                Some(k) => Ok(val(Vla::Block(Arc::from(k.as_str())))),
                None => Err(automation("Key not found")),
            },
            v => {
                let i = v.as_number().ok_or_else(|| LispError::bad_arg("stringp", v))? as usize;
                let k = doc(ctx)?.blocks.keys().nth(i).cloned().ok_or_else(|| automation("Invalid index"))?;
                Ok(val(Vla::Block(Arc::from(k.as_str()))))
            }
        },
        (Vla::Block(_) | Vla::Model, "ITEM") => {
            let i = index(a, 0)?;
            let items = items(ctx, o)?;
            items.into_iter().nth(i).ok_or_else(|| automation("Invalid index"))
        }
        (Vla::Blocks, "ADD") => {
            let base = point(a, 0)?;
            let n = text(a, 1)?;
            let d = doc_mut(ctx)?;
            if let Some(k) = block_key(d, &n) {
                return Ok(val(Vla::Block(Arc::from(k.as_str()))));
            }
            if !crate::cmd::blocks::valid_block_name(&n) {
                return Err(automation("Invalid block name"));
            }
            let mut b = cadcraft_doc::Block::new(&n);
            b.base = base;
            d.blocks.insert(n.clone(), Arc::new(b));
            ctx.env.block_next = None;
            ctx.s.touch();
            Ok(val(Vla::Block(Arc::from(n.as_str()))))
        }
        (Vla::Model | Vla::Block(_), "ADDLINE") => {
            let (p1, p2) = (point(a, 0)?, point(a, 1)?);
            add_to(ctx, o, EntityKind::Line(cadcraft_doc::Line { a: p1, b: p2 }))
        }
        (Vla::Model | Vla::Block(_), "ADDTEXT") => {
            let s = text(a, 0)?;
            let p = point(a, 1)?;
            let h = num(a, 2)?;
            if h <= 0.0 {
                return Err(automation("Invalid argument"));
            }
            let style = doc(ctx)?.header.str("TEXTSTYLE", "Standard");
            let t = cadcraft_doc::Text {
                insert: p,
                align_pt: None,
                height: h,
                value: s,
                rotation: 0.0,
                width_factor: 1.0,
                oblique: 0.0,
                style,
                halign: cadcraft_doc::HAlign::Left,
                valign: cadcraft_doc::VAlign::Baseline,
                backwards: false,
                upside_down: false,
            };
            add_to(ctx, o, EntityKind::Text(t))
        }
        (Vla::Model, "ADDTABLE") => add_table(ctx, a),
        (Vla::Ent(h), "DELETE") => {
            entity_of(ctx, o)?;
            doc_mut(ctx)?.remove_entity(*h);
            ctx.s.touch();
            Ok(Value::Nil)
        }
        (Vla::BlockEnt(b, h), "DELETE") => {
            let d = doc_mut(ctx)?;
            let blk = d.blocks.get_mut(&**b).ok_or_else(|| automation("Object was erased"))?;
            if Arc::make_mut(blk).entities.remove(*h).is_none() {
                return Err(automation("Object was erased"));
            }
            ctx.env.block_next = None;
            ctx.s.touch();
            Ok(Value::Nil)
        }
        (Vla::Ent(_) | Vla::BlockEnt(..), "UPDATE") | (Vla::Doc | Vla::App, "REGEN" | "UPDATE") => Ok(Value::Nil),
        _ => Err(unknown(name)),
    }
}

/// The members of a collection object (`vlax-for`, `Item`).
pub(crate) fn items(ctx: &Ctx<'_>, o: &Vla) -> Result<Vec<Value>, LispError> {
    let d = doc(ctx)?;
    Ok(match o {
        Vla::Model => d.model.iter().map(|e| val(Vla::Ent(e.handle))).collect(),
        Vla::Block(n) => match d.block(n) {
            Some(b) => b.entities.iter().map(|e| val(Vla::BlockEnt(n.clone(), e.handle))).collect(),
            None => return Err(automation("Object was erased")),
        },
        Vla::Blocks => d.blocks.keys().map(|k| val(Vla::Block(Arc::from(k.as_str())))).collect(),
        _ => return Err(automation("Not a collection")),
    })
}

/// `vlax-for`: the collection's members as a list.
pub(crate) fn collection(ctx: &Ctx<'_>, v: &Value) -> Result<Value, LispError> {
    Ok(Value::list(items(ctx, &obj(v)?)?))
}

// ---------------------------------------------------------------- the functions

/// `vla-get-…`, `vla-put-…` and `vla-…` methods.
fn dispatch(ctx: &mut Ctx<'_>, name: &str, a: Vec<Value>) -> Result<Flow, LispError> {
    let o = obj(a.first().ok_or_else(too_few)?)?;
    let rest = &a[1..];
    let v = if let Some(p) = name.strip_prefix("VLA-GET-") {
        get(ctx, &o, p, rest)?
    } else if let Some(p) = name.strip_prefix("VLA-PUT-") {
        put(ctx, &o, p, rest)?
    } else {
        method(ctx, &o, name.trim_start_matches("VLA-"), rest)?
    };
    Ok(Flow::Value(v))
}

macro_rules! vla_fns {
    ($($f:ident $name:literal),* $(,)?) => {
        $(fn $f(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> { dispatch(c, $name, a) })*
        static VLA_FNS: &[Builtin] = &[$(Builtin { name: $name, kind: BuiltinKind::Ctx($f) }),*];
    };
}

vla_fns!(
    get_activedocument "VLA-GET-ACTIVEDOCUMENT",
    get_application "VLA-GET-APPLICATION",
    get_modelspace "VLA-GET-MODELSPACE",
    get_blocks "VLA-GET-BLOCKS",
    get_document "VLA-GET-DOCUMENT",
    get_name "VLA-GET-NAME",
    get_count "VLA-GET-COUNT",
    get_handle "VLA-GET-HANDLE",
    get_objectid "VLA-GET-OBJECTID",
    get_objectid32 "VLA-GET-OBJECTID32",
    get_objectname "VLA-GET-OBJECTNAME",
    get_layer "VLA-GET-LAYER",
    get_color "VLA-GET-COLOR",
    get_rows "VLA-GET-ROWS",
    get_columns "VLA-GET-COLUMNS",
    get_insertionpoint "VLA-GET-INSERTIONPOINT",
    get_textalignmentpoint "VLA-GET-TEXTALIGNMENTPOINT",
    get_textstring "VLA-GET-TEXTSTRING",
    get_height "VLA-GET-HEIGHT",
    get_startpoint "VLA-GET-STARTPOINT",
    get_endpoint "VLA-GET-ENDPOINT",
    put_layer "VLA-PUT-LAYER",
    put_color "VLA-PUT-COLOR",
    put_alignment "VLA-PUT-ALIGNMENT",
    put_textalignmentpoint "VLA-PUT-TEXTALIGNMENTPOINT",
    put_insertionpoint "VLA-PUT-INSERTIONPOINT",
    put_textstring "VLA-PUT-TEXTSTRING",
    put_height "VLA-PUT-HEIGHT",
    put_horzcellmargin "VLA-PUT-HORZCELLMARGIN",
    put_vertcellmargin "VLA-PUT-VERTCELLMARGIN",
    put_regeneratetablesuppressed "VLA-PUT-REGENERATETABLESUPPRESSED",
    m_item "VLA-ITEM",
    m_add "VLA-ADD",
    m_delete "VLA-DELETE",
    m_update "VLA-UPDATE",
    m_regen "VLA-REGEN",
    m_addline "VLA-ADDLINE",
    m_addtext "VLA-ADDTEXT",
    m_addtable "VLA-ADDTABLE",
    m_settext "VLA-SETTEXT",
    m_gettext "VLA-GETTEXT",
    m_settextstring "VLA-SETTEXTSTRING",
    m_gettextstring "VLA-GETTEXTSTRING",
    m_setvalue "VLA-SETVALUE",
    m_getvalue "VLA-GETVALUE",
    m_getcellvalue "VLA-GETCELLVALUE",
    m_setcellformat "VLA-SETCELLFORMAT",
    m_getcellformat "VLA-GETCELLFORMAT",
    m_setformula "VLA-SETFORMULA",
    m_getformula "VLA-GETFORMULA",
    m_setcelltextheight "VLA-SETCELLTEXTHEIGHT",
    m_getcelltextheight "VLA-GETCELLTEXTHEIGHT",
    m_setcellalignment "VLA-SETCELLALIGNMENT",
    m_getcellalignment "VLA-GETCELLALIGNMENT",
    m_setrowheight "VLA-SETROWHEIGHT",
    m_getrowheight "VLA-GETROWHEIGHT",
    m_setcolumnwidth "VLA-SETCOLUMNWIDTH",
    m_getcolumnwidth "VLA-GETCOLUMNWIDTH",
    m_setbtr "VLA-SETBLOCKTABLERECORDID",
    m_setbtr32 "VLA-SETBLOCKTABLERECORDID32",
    m_getbtr "VLA-GETBLOCKTABLERECORDID",
    m_getbtr32 "VLA-GETBLOCKTABLERECORDID32",
    m_setblockscale "VLA-SETBLOCKSCALE",
    m_getblockscale "VLA-GETBLOCKSCALE",
    m_setautoscale "VLA-SETAUTOSCALE",
    m_insertrows "VLA-INSERTROWS",
    m_deleterows "VLA-DELETEROWS",
    m_mergecells "VLA-MERGECELLS",
    m_unmergecells "VLA-UNMERGECELLS",
    m_recompute "VLA-RECOMPUTETABLEBLOCK",
    m_generatelayout "VLA-GENERATELAYOUT",
    get_visible "VLA-GET-VISIBLE",
    put_visible "VLA-PUT-VISIBLE",
    get_workbooks "VLA-GET-WORKBOOKS",
    get_worksheets "VLA-GET-WORKSHEETS",
    get_sheets "VLA-GET-SHEETS",
    get_activesheet "VLA-GET-ACTIVESHEET",
    get_activeworkbook "VLA-GET-ACTIVEWORKBOOK",
    get_cells "VLA-GET-CELLS",
    get_range "VLA-GET-RANGE",
    get_value "VLA-GET-VALUE",
    put_value "VLA-PUT-VALUE",
    get_value2 "VLA-GET-VALUE2",
    put_value2 "VLA-PUT-VALUE2",
    put_displayalerts "VLA-PUT-DISPLAYALERTS",
    m_saveas "VLA-SAVEAS",
    m_save "VLA-SAVE",
    m_quit "VLA-QUIT",
    m_close "VLA-CLOSE",
    m_open "VLA-OPEN",
);

fn get_acad_object(_c: &mut Ctx<'_>, _a: Vec<Value>) -> Result<Flow, LispError> {
    Ok(Flow::Value(val(Vla::App)))
}

fn ename_to_vla(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let h = match arg(&a, 0)? {
        Value::Ename(h) => *h,
        other => return Err(LispError::bad_arg("lentityp", other)),
    };
    let d = doc(c)?;
    if d.entity(h).is_some() {
        return Ok(Flow::Value(val(Vla::Ent(h))));
    }
    for (name, b) in d.blocks.iter() {
        if b.entities.get(h).is_some() {
            return Ok(Flow::Value(val(Vla::BlockEnt(Arc::from(name.as_str()), h))));
        }
    }
    Err(automation("Object was erased"))
}

fn vla_to_ename(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    match obj(arg(&a, 0)?)? {
        Vla::Ent(h) | Vla::BlockEnt(_, h) => Ok(Flow::Value(Value::Ename(h))),
        _ => Err(automation("The object has no entity name")),
    }
}

fn three_d_point(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let nums: Vec<f64> = if a.len() == 1 {
        a[0].iter().map(|v| v.as_number().ok_or_else(|| LispError::bad_arg("numberp", &v))).collect::<Result<_, _>>()?
    } else {
        a.iter().map(|v| v.as_number().ok_or_else(|| LispError::bad_arg("numberp", v))).collect::<Result<_, _>>()?
    };
    if nums.len() < 2 || nums.len() > 3 {
        return Err(too_few());
    }
    Ok(Flow::Value(Value::list(vec![Value::Real(nums[0]), Value::Real(nums[1]), Value::Real(nums.get(2).copied().unwrap_or(0.0))])))
}

fn make_variant(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = a.first().cloned().unwrap_or_default();
    let ty = a.get(1).and_then(Value::as_number).map(|t| t as i64);
    Ok(Flow::Value(match (ty, &v) {
        (Some(2 | 3), x) => x.as_number().map_or(v.clone(), |n| Value::Int(n as i32)),
        (Some(4 | 5), x) => x.as_number().map_or(v.clone(), Value::Real),
        (Some(8), Value::Int(n)) => Value::str(&n.to_string()),
        (Some(8), Value::Real(r)) => Value::str(&fmt_num(*r, None)),
        _ => v,
    }))
}

fn identity(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    Ok(Flow::Value(a.first().cloned().unwrap_or_default()))
}

fn variant_type(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    Ok(Flow::Value(Value::Int(match a.first() {
        None | Some(Value::Nil) => 0,
        Some(Value::Int(_)) => 3,
        Some(Value::Real(_)) => 5,
        Some(Value::Str(_)) => 8,
        Some(Value::Vla(_)) => 9,
        Some(_) => 12,
    })))
}

/// `vlax-get-or-create-object`, `vlax-get-object` and `vlax-create-object`: another program's
/// object by its ProgID ("Excel.Application"), on Windows in the desktop app; nil elsewhere, so
/// programs fall back to what they do when the program isn't installed.
fn com_object(a: &[Value], existing: bool, new: bool) -> Result<Flow, LispError> {
    let id = match arg(a, 0)? {
        Value::Str(s) => s.to_string(),
        other => return Err(LispError::bad_arg("stringp", other)),
    };
    if !super::com::external_allowed() {
        return Ok(Flow::Value(Value::Nil));
    }
    Ok(Flow::Value(super::com::create(&id, existing, new).map_or(Value::Nil, com_value)))
}

fn get_or_create_object(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    com_object(&a, true, true)
}

fn get_object(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    com_object(&a, true, false)
}

fn create_object(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    com_object(&a, false, true)
}

fn nil_fn(_c: &mut Ctx<'_>, _a: Vec<Value>) -> Result<Flow, LispError> {
    Ok(Flow::Value(Value::Nil))
}

fn t_fn(_c: &mut Ctx<'_>, _a: Vec<Value>) -> Result<Flow, LispError> {
    Ok(Flow::Value(Value::t()))
}

fn get_property(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let o = obj(arg(&a, 0)?)?;
    let p = name_of(arg(&a, 1)?)?;
    let rest = &a[2..];
    let v = match get(c, &o, &p, rest) {
        Ok(v) => v,
        Err(_) if !rest.is_empty() || p == "ITEM" => method(c, &o, &p, rest)?,
        Err(e) => return Err(e),
    };
    Ok(Flow::Value(v))
}

fn put_property(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let o = obj(arg(&a, 0)?)?;
    let p = name_of(arg(&a, 1)?)?;
    Ok(Flow::Value(put(c, &o, &p, &a[2..])?))
}

fn invoke(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let o = obj(arg(&a, 0)?)?;
    let p = name_of(arg(&a, 1)?)?;
    Ok(Flow::Value(method(c, &o, &p, &a[2..])?))
}

fn erased_p(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let o = obj(arg(&a, 0)?)?;
    let gone = match &o {
        Vla::Ent(_) | Vla::BlockEnt(..) => entity(doc(c)?, &o).is_none(),
        Vla::Block(n) => doc(c)?.block(n).is_none(),
        _ => false,
    };
    Ok(Flow::Value(Value::bool(gone)))
}

fn property_available_p(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let o = obj(arg(&a, 0)?)?;
    let p = name_of(arg(&a, 1)?)?;
    Ok(Flow::Value(Value::bool(get(c, &o, &p, &[]).is_ok())))
}

fn method_applicable_p(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let o = obj(arg(&a, 0)?)?;
    let p = name_of(arg(&a, 1)?)?;
    let is_table = matches!(&o, Vla::Ent(_)) && matches!(entity(doc(c)?, &o).map(|e| matches!(e.kind, EntityKind::Table(_))), Some(true));
    const TABLE: &[&str] = &[
        "SETTEXT",
        "GETTEXT",
        "SETVALUE",
        "GETVALUE",
        "GETCELLVALUE",
        "SETCELLFORMAT",
        "SETFORMULA",
        "GETFORMULA",
        "SETCELLTEXTHEIGHT",
        "SETCELLALIGNMENT",
        "SETROWHEIGHT",
        "SETCOLUMNWIDTH",
        "SETBLOCKTABLERECORDID",
        "SETBLOCKTABLERECORDID32",
        "SETBLOCKSCALE",
        "SETAUTOSCALE",
        "INSERTROWS",
        "DELETEROWS",
        "MERGECELLS",
        "RECOMPUTETABLEBLOCK",
    ];
    let ok = match (&o, p.as_str()) {
        (Vla::Ent(_), m) if is_table && TABLE.contains(&m) => true,
        (Vla::Ent(_) | Vla::BlockEnt(..), "DELETE" | "UPDATE") => true,
        (Vla::Model | Vla::Block(_), "ADDLINE" | "ADDTEXT" | "ITEM") => true,
        (Vla::Model, "ADDTABLE") => true,
        (Vla::Blocks, "ITEM" | "ADD") => true,
        _ => false,
    };
    Ok(Flow::Value(Value::bool(ok)))
}

// ---------------------------------------------------------------- vlax-ldata

/// Where `vlax-ldata-…` keeps its data in the drawing: a header string the file writer saves in
/// a CADCraft XRECORD of the named object dictionary.
pub const LDATA_VAR: &str = "CADCRAFT_LDATA";

/// LISP data as text that reads back the same (reals keep every digit).
fn ldata_text(out: &mut String, v: &Value, depth: usize) {
    if depth > 200 {
        out.push_str("nil");
        return;
    }
    match v {
        Value::Nil => out.push_str("nil"),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Real(r) if r.is_finite() => {
            let s = format!("{r:?}");
            out.push_str(&if s.contains('.') || s.contains('e') { s } else { format!("{s}.0") });
        }
        Value::Real(_) => out.push_str("0.0"),
        Value::Str(_) | Value::Sym(_) => out.push_str(&super::value::to_text(v, true)),
        Value::Cons(_) => {
            out.push('(');
            let mut cur = v.clone();
            let mut first = true;
            loop {
                match cur {
                    Value::Cons(c) => {
                        if !first {
                            out.push(' ');
                        }
                        first = false;
                        ldata_text(out, &c.car, depth + 1);
                        cur = c.cdr.clone();
                    }
                    Value::Nil => break,
                    other => {
                        out.push_str(" . ");
                        ldata_text(out, &other, depth + 1);
                        break;
                    }
                }
            }
            out.push(')');
        }
        // Objects, enames and functions don't outlive the session.
        _ => out.push_str("nil"),
    }
}

/// The drawing's ldata: ((dict key value) …).
fn ldata_all(d: &Drawing) -> Vec<(String, String, Value)> {
    let text = d.header.str(LDATA_VAR, "");
    if text.trim().is_empty() {
        return Vec::new();
    }
    let Ok(forms) = super::read::read_all(&text) else { return Vec::new() };
    let mut out = Vec::new();
    for f in forms.into_iter().take(10_000) {
        let items = f.to_vec();
        if let (Some(Value::Str(d)), Some(Value::Str(k))) = (items.first(), items.get(1)) {
            out.push((d.to_string(), k.to_string(), items.get(2).cloned().unwrap_or_default()));
        }
    }
    out
}

fn ldata_store(ctx: &mut Ctx<'_>, all: &[(String, String, Value)]) -> Result<(), LispError> {
    let mut s = String::new();
    for (d, k, v) in all {
        s.push('(');
        ldata_text(&mut s, &Value::str(d), 0);
        s.push(' ');
        ldata_text(&mut s, &Value::str(k), 0);
        s.push(' ');
        ldata_text(&mut s, v, 0);
        s.push_str(")\n");
    }
    if s.len() > 4_000_000 {
        return Err(LispError::new("vlax-ldata: too much data"));
    }
    doc_mut(ctx)?.header.set_str(LDATA_VAR, &s);
    ctx.s.touch();
    Ok(())
}

fn ldata_dict(v: &Value) -> Result<String, LispError> {
    match v {
        Value::Str(s) => Ok(s.to_ascii_uppercase()),
        Value::Vla(o) => Ok(format!(
            "#OBJ:{}",
            match &**o {
                Vla::Ent(h) | Vla::BlockEnt(_, h) => h.hex(),
                other => other.printed(),
            }
        )),
        Value::Ename(h) => Ok(format!("#OBJ:{}", h.hex())),
        other => Err(LispError::bad_arg("stringp", other)),
    }
}

fn ldata_put(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let dict = ldata_dict(arg(&a, 0)?)?;
    let key = match arg(&a, 1)? {
        Value::Str(s) => s.to_string(),
        other => return Err(LispError::bad_arg("stringp", other)),
    };
    let v = arg(&a, 2)?.clone();
    let mut all = ldata_all(doc(c)?);
    all.retain(|(d, k, _)| !(d.eq_ignore_ascii_case(&dict) && k.eq_ignore_ascii_case(&key)));
    if !v.is_nil() {
        all.push((dict, key, v.clone()));
    }
    ldata_store(c, &all)?;
    Ok(Flow::Value(v))
}

fn ldata_get(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let dict = ldata_dict(arg(&a, 0)?)?;
    let key = match arg(&a, 1)? {
        Value::Str(s) => s.to_string(),
        other => return Err(LispError::bad_arg("stringp", other)),
    };
    let v = ldata_all(doc(c)?)
        .into_iter()
        .find(|(d, k, _)| d.eq_ignore_ascii_case(&dict) && k.eq_ignore_ascii_case(&key))
        .map(|(_, _, v)| v)
        .unwrap_or_else(|| a.get(2).cloned().unwrap_or_default());
    Ok(Flow::Value(v))
}

fn ldata_delete(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let dict = ldata_dict(arg(&a, 0)?)?;
    let key = match arg(&a, 1)? {
        Value::Str(s) => s.to_string(),
        other => return Err(LispError::bad_arg("stringp", other)),
    };
    let mut all = ldata_all(doc(c)?);
    let n = all.len();
    all.retain(|(d, k, _)| !(d.eq_ignore_ascii_case(&dict) && k.eq_ignore_ascii_case(&key)));
    let gone = all.len() != n;
    if gone {
        ldata_store(c, &all)?;
    }
    Ok(Flow::Value(Value::bool(gone)))
}

fn ldata_list(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let dict = ldata_dict(arg(&a, 0)?)?;
    let items: Vec<Value> =
        ldata_all(doc(c)?).into_iter().filter(|(d, _, _)| d.eq_ignore_ascii_case(&dict)).map(|(_, k, v)| Value::cons(Value::str(&k), v)).collect();
    Ok(Flow::Value(Value::list(items)))
}

// ---------------------------------------------------------------- reactors

fn reactor_arg(v: &Value) -> Result<u32, LispError> {
    match v {
        Value::Vla(o) => match **o {
            Vla::Reactor(id, _) => Ok(id),
            _ => Err(LispError::bad_arg("VLR-REACTOR", v)),
        },
        other => Err(LispError::bad_arg("VLR-REACTOR", other)),
    }
}

fn reactor_mut<'a>(env: &'a mut Env, v: &Value) -> Result<&'a mut Reactor, LispError> {
    let id = reactor_arg(v)?;
    env.vla.reactors.iter_mut().find(|r| r.id == id).ok_or_else(|| LispError::bad_arg("VLR-REACTOR", v))
}

fn callbacks(v: &Value) -> Result<Vec<(String, Value)>, LispError> {
    let mut out = Vec::new();
    for item in v.iter() {
        let Value::Cons(c) = &item else { return Err(LispError::bad_arg("consp", &item)) };
        let Value::Sym(ev) = &c.car else { return Err(LispError::bad_arg("symbolp", &c.car)) };
        out.push((ev.name().to_ascii_uppercase(), c.cdr.clone()));
    }
    Ok(out)
}

fn owner_handles(v: &Value) -> Result<Vec<Handle>, LispError> {
    let mut out = Vec::new();
    for item in v.iter() {
        match &item {
            Value::Vla(o) => match &**o {
                Vla::Ent(h) | Vla::BlockEnt(_, h) => out.push(*h),
                _ => return Err(LispError::bad_arg("VLA-OBJECT", &item)),
            },
            other => return Err(LispError::bad_arg("VLA-OBJECT", other)),
        }
    }
    Ok(out)
}

fn new_reactor(env: &mut Env, object: bool, owners: Vec<Handle>, data: Value, events: Vec<(String, Value)>) -> Value {
    env.vla.next_reactor += 1;
    let id = env.vla.next_reactor;
    env.vla.reactors.push(Reactor { id, object, owners, data, events, enabled: true });
    // Watch from now on: what the objects are now is no change.
    env.vla.seen = None;
    val(Vla::Reactor(id, object))
}

fn object_reactor(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let owners = owner_handles(arg(&a, 0)?)?;
    let data = arg(&a, 1)?.clone();
    let events = callbacks(arg(&a, 2)?)?;
    Ok(Flow::Value(new_reactor(c.env, true, owners, data, events)))
}

fn command_reactor(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let data = arg(&a, 0)?.clone();
    let events = callbacks(arg(&a, 1)?)?;
    Ok(Flow::Value(new_reactor(c.env, false, Vec::new(), data, events)))
}

/// A reactor type that never fires here (editor, document, database…): made so routines that
/// set one up go on.
fn other_reactor(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let data = a.first().cloned().unwrap_or_default();
    Ok(Flow::Value(new_reactor(c.env, false, Vec::new(), data, Vec::new())))
}

fn vlr_remove(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    let r = reactor_mut(c.env, &v)?;
    let was = r.enabled;
    r.enabled = false;
    Ok(Flow::Value(if was { v } else { Value::Nil }))
}

fn vlr_add(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    let r = reactor_mut(c.env, &v)?;
    let was = r.enabled;
    r.enabled = true;
    c.env.vla.seen = None;
    Ok(Flow::Value(if was { Value::Nil } else { v }))
}

fn vlr_remove_all(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let only = match a.first() {
        Some(Value::Sym(s)) => Some(s.name().eq_ignore_ascii_case(":VLR-OBJECT-REACTOR")),
        _ => None,
    };
    for r in &mut c.env.vla.reactors {
        if only.is_none_or(|o| o == r.object) {
            r.enabled = false;
        }
    }
    Ok(Flow::Value(Value::Nil))
}

fn vlr_added_p(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    Ok(Flow::Value(Value::bool(reactor_mut(c.env, &v)?.enabled)))
}

fn vlr_data(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    Ok(Flow::Value(reactor_mut(c.env, &v)?.data.clone()))
}

fn vlr_data_set(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    let d = arg(&a, 1)?.clone();
    reactor_mut(c.env, &v)?.data = d.clone();
    Ok(Flow::Value(d))
}

fn vlr_owners(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    let owners = reactor_mut(c.env, &v)?.owners.clone();
    Ok(Flow::Value(Value::list(owners.into_iter().map(|h| val(Vla::Ent(h))).collect::<Vec<_>>())))
}

fn vlr_owner_add(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    let o = arg(&a, 1)?.clone();
    let hs = owner_handles(&Value::list(vec![o.clone()]))?;
    let r = reactor_mut(c.env, &v)?;
    for h in hs {
        if !r.owners.contains(&h) {
            r.owners.push(h);
        }
    }
    c.env.vla.seen = None;
    Ok(Flow::Value(o))
}

fn vlr_owner_remove(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    let o = arg(&a, 1)?.clone();
    let hs = owner_handles(&Value::list(vec![o.clone()]))?;
    reactor_mut(c.env, &v)?.owners.retain(|h| !hs.contains(h));
    Ok(Flow::Value(o))
}

fn vlr_reactions(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    let ev = reactor_mut(c.env, &v)?.events.clone();
    Ok(Flow::Value(Value::list(ev.into_iter().map(|(e, f)| Value::cons(Value::sym(&e), f)).collect::<Vec<_>>())))
}

fn vlr_type(c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    let v = arg(&a, 0)?.clone();
    let object = reactor_mut(c.env, &v)?.object;
    Ok(Flow::Value(Value::sym(if object { ":VLR-OBJECT-REACTOR" } else { ":VLR-COMMAND-REACTOR" })))
}

fn vlr_reactors(c: &mut Ctx<'_>, _a: Vec<Value>) -> Result<Flow, LispError> {
    let mut objs = Vec::new();
    let mut cmds = Vec::new();
    for r in c.env.vla.reactors.iter().filter(|r| r.enabled) {
        if r.object {
            objs.push(val(Vla::Reactor(r.id, true)));
        } else {
            cmds.push(val(Vla::Reactor(r.id, false)));
        }
    }
    let mut out = Vec::new();
    if !objs.is_empty() {
        out.push(Value::cons(Value::sym(":VLR-OBJECT-REACTOR"), Value::list(objs)));
    }
    if !cmds.is_empty() {
        out.push(Value::cons(Value::sym(":VLR-COMMAND-REACTOR"), Value::list(cmds)));
    }
    Ok(Flow::Value(Value::list(out)))
}

fn vlr_pers(_c: &mut Ctx<'_>, a: Vec<Value>) -> Result<Flow, LispError> {
    Ok(Flow::Value(a.first().cloned().unwrap_or_default()))
}

/// The calls the reactors make now: `:vlr-modified` for each watched object that changed since
/// they last looked, then the command reactors' calls for a command that ended meanwhile (or for
/// a change made outside a command). Nothing when a LISP routine ran meanwhile: what it changed
/// is its own doing. `ended`: commands ended so far, the last one's name and whether it was
/// cancelled. Each call is a form ready to evaluate.
pub(crate) fn due(env: &mut Env, d: &Drawing, revision: u64, ended: (u64, Option<&(String, bool)>), runs: u64) -> Vec<Value> {
    let st = &mut env.vla;
    if !st.reactors.iter().any(|r| r.enabled && !r.events.is_empty()) {
        st.seen = None;
        st.snap.clear();
        return Vec::new();
    }
    let now = (revision, ended.0, runs);
    let watched: Vec<Handle> = st.reactors.iter().filter(|r| r.enabled && r.object).flat_map(|r| r.owners.iter().copied()).collect();
    let current = |h: Handle| d.entity(h).cloned();
    let fresh = match st.seen {
        None => true,
        Some((_, _, r)) => r != runs,
    };
    if fresh {
        st.snap = watched.iter().map(|h| (*h, current(*h))).collect();
        st.seen = Some(now);
        return Vec::new();
    }
    if st.seen == Some(now) {
        return Vec::new();
    }
    let quote = |v: Value| Value::list(vec![Value::sym("QUOTE"), v]);
    // (vl-catch-all-apply 'f '(args…)): each callback runs on its own, so an error in one
    // doesn't stop the others.
    let call = |f: &Value, args: Vec<Value>| Value::list(vec![Value::sym("VL-CATCH-ALL-APPLY"), quote(f.clone()), quote(Value::list(args))]);
    let mut forms = Vec::new();
    let mut changed_any = false;
    for r in st.reactors.iter().filter(|r| r.enabled && r.object) {
        for h in &r.owners {
            let now_e = current(*h);
            let before = st.snap.get(h).cloned().flatten();
            let changed = match (&before, &now_e) {
                (Some(a), Some(b)) => !Arc::ptr_eq(a, b) && a != b,
                (None, None) => false,
                _ => true,
            };
            if !changed {
                continue;
            }
            changed_any = true;
            let ev = if now_e.is_none() { ":VLR-ERASED" } else { ":VLR-MODIFIED" };
            for (e, f) in r.events.iter().filter(|(e, _)| e == ev) {
                let _ = e;
                forms.push(call(f, vec![val(Vla::Ent(*h)), val(Vla::Reactor(r.id, true)), Value::Nil]));
            }
        }
    }
    let command_ended = st.seen.is_some_and(|s| s.1 != ended.0);
    if command_ended || changed_any {
        let (name, cancelled) = match ended.1 {
            Some((n, c)) if command_ended => (n.to_ascii_uppercase(), *c),
            _ => (String::new(), false),
        };
        let ev = if cancelled { ":VLR-COMMANDCANCELLED" } else { ":VLR-COMMANDENDED" };
        for r in st.reactors.iter().filter(|r| r.enabled && !r.object) {
            for (_, f) in r.events.iter().filter(|(e, _)| e == ev) {
                forms.push(call(f, vec![val(Vla::Reactor(r.id, false)), Value::list(vec![Value::str(&name)])]));
            }
        }
    }
    st.snap = watched.iter().map(|h| (*h, current(*h))).collect();
    st.seen = Some(now);
    forms
}

// ---------------------------------------------------------------- the table of functions

fn vlax_ctx(name: &'static str, f: fn(&mut Ctx<'_>, Vec<Value>) -> Result<Flow, LispError>) -> Builtin {
    Builtin { name, kind: BuiltinKind::Ctx(f) }
}

static VLAX_FNS: std::sync::LazyLock<Vec<Builtin>> = std::sync::LazyLock::new(|| {
    vec![
        vlax_ctx("VLAX-GET-ACAD-OBJECT", get_acad_object),
        vlax_ctx("VLAX-ENAME->VLA-OBJECT", ename_to_vla),
        vlax_ctx("VLAX-VLA-OBJECT->ENAME", vla_to_ename),
        vlax_ctx("VLAX-3D-POINT", three_d_point),
        vlax_ctx("VLAX-MAKE-VARIANT", make_variant),
        vlax_ctx("VLAX-VARIANT-VALUE", identity),
        vlax_ctx("VLAX-VARIANT-CHANGE-TYPE", make_variant),
        vlax_ctx("VLAX-VARIANT-TYPE", variant_type),
        vlax_ctx("VLAX-SAFEARRAY->LIST", identity),
        vlax_ctx("VLAX-GET-PROPERTY", get_property),
        vlax_ctx("VLAX-GET", get_property),
        vlax_ctx("VLAX-PUT-PROPERTY", put_property),
        vlax_ctx("VLAX-PUT", put_property),
        vlax_ctx("VLAX-INVOKE-METHOD", invoke),
        vlax_ctx("VLAX-INVOKE", invoke),
        vlax_ctx("VLAX-RELEASE-OBJECT", nil_fn),
        vlax_ctx("VLAX-OBJECT-RELEASED-P", nil_fn),
        vlax_ctx("VLAX-ERASED-P", erased_p),
        vlax_ctx("VLAX-READ-ENABLED-P", t_fn),
        vlax_ctx("VLAX-WRITE-ENABLED-P", t_fn),
        vlax_ctx("VLAX-TYPEINFO-AVAILABLE-P", t_fn),
        vlax_ctx("VLAX-PROPERTY-AVAILABLE-P", property_available_p),
        vlax_ctx("VLAX-METHOD-APPLICABLE-P", method_applicable_p),
        vlax_ctx("VLAX-GET-OR-CREATE-OBJECT", get_or_create_object),
        vlax_ctx("VLAX-GET-OBJECT", get_object),
        vlax_ctx("VLAX-CREATE-OBJECT", create_object),
        vlax_ctx("VLAX-LDATA-PUT", ldata_put),
        vlax_ctx("VLAX-LDATA-GET", ldata_get),
        vlax_ctx("VLAX-LDATA-DELETE", ldata_delete),
        vlax_ctx("VLAX-LDATA-LIST", ldata_list),
        vlax_ctx("VLAX-LDATA-TEST", t_fn),
        vlax_ctx("VLR-OBJECT-REACTOR", object_reactor),
        vlax_ctx("VLR-COMMAND-REACTOR", command_reactor),
        vlax_ctx("VLR-EDITOR-REACTOR", other_reactor),
        vlax_ctx("VLR-DWG-REACTOR", other_reactor),
        vlax_ctx("VLR-DOCMANAGER-REACTOR", other_reactor),
        vlax_ctx("VLR-LISP-REACTOR", other_reactor),
        vlax_ctx("VLR-MOUSE-REACTOR", other_reactor),
        vlax_ctx("VLR-SYSVAR-REACTOR", other_reactor),
        vlax_ctx("VLR-REMOVE", vlr_remove),
        vlax_ctx("VLR-ADD", vlr_add),
        vlax_ctx("VLR-REMOVE-ALL", vlr_remove_all),
        vlax_ctx("VLR-ADDED-P", vlr_added_p),
        vlax_ctx("VLR-DATA", vlr_data),
        vlax_ctx("VLR-DATA-SET", vlr_data_set),
        vlax_ctx("VLR-OWNERS", vlr_owners),
        vlax_ctx("VLR-OWNER-ADD", vlr_owner_add),
        vlax_ctx("VLR-OWNER-REMOVE", vlr_owner_remove),
        vlax_ctx("VLR-REACTIONS", vlr_reactions),
        vlax_ctx("VLR-TYPE", vlr_type),
        vlax_ctx("VLR-REACTORS", vlr_reactors),
        vlax_ctx("VLR-PERS", vlr_pers),
        vlax_ctx("VLR-NOTIFICATION", nil_fn),
    ]
});

/// Put the ActiveX functions and `:vlax-true` / `:vlax-false` into an environment.
pub fn install(env: &mut Env) {
    for b in VLA_FNS {
        env.globals.insert(Sym::new(b.name), Value::Subr(b));
    }
    for b in VLAX_FNS.iter() {
        env.globals.insert(Sym::new(b.name), Value::Subr(b));
    }
    for s in [":VLAX-TRUE", ":VLAX-FALSE", ":VLAX-NULL"] {
        env.globals.insert(Sym::new(s), Value::sym(s));
    }
}

/// Take what the watched objects are now as unchanged: after a routine, whose own changes are no
/// command's.
pub(crate) fn resync(env: &mut Env, d: &Drawing, revision: u64, ended: u64, runs: u64) {
    let st = &mut env.vla;
    if st.reactors.is_empty() {
        return;
    }
    st.snap =
        st.reactors.iter().filter(|r| r.enabled && r.object).flat_map(|r| r.owners.iter().copied()).map(|h| (h, d.entity(h).cloned())).collect();
    st.seen = Some((revision, ended, runs));
}

impl Session {
    /// The reactor calls due in the active drawing now (see [`due`]); none while a routine runs.
    fn vla_due(&mut self) -> Vec<Value> {
        let Ok(st) = self.state() else { return Vec::new() };
        let (uid, revision) = (st.uid, st.revision);
        let ended = (self.commands_ended, self.last_ended.clone());
        let runs = self.lisp_runs();
        let Some(doc) = self.docs.iter().find(|d| d.uid == uid).map(|d| d.doc.clone()) else { return Vec::new() };
        let Some(env) = self.lisp_env_mut(uid) else { return Vec::new() };
        if env.vla.reactors.is_empty() {
            return Vec::new();
        }
        let forms = due(env, &doc, revision, (ended.0, ended.1.as_ref()), runs);
        forms
    }

    /// A command ended: note the reactor calls it sets off; they run once nothing else does
    /// ([`Session::vla_reactors`]). A command a routine runs is the routine's doing.
    pub(crate) fn vla_after_command(&mut self) {
        if self.lisp_running() {
            return;
        }
        let forms = self.vla_due();
        self.lisp_queue_reactors(forms);
    }

    /// Fire the reactors of the active drawing's routines when nothing runs (called each frame).
    pub(crate) fn vla_reactors(&mut self) {
        if self.lisp_running() || self.running.is_some() || self.suspended.is_some() {
            return;
        }
        let mut forms = self.lisp_take_reactors();
        forms.extend(self.vla_due());
        if !forms.is_empty() {
            self.lisp_run_reactors(forms);
        }
    }
}
