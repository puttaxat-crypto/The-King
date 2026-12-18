//! DCL dialogs: `load_dialog`, `new_dialog`, `start_dialog` and the tile functions.
//!
//! A `.dcl` file is parsed into definitions; `new_dialog` resolves one into a tree of tiles
//! and puts it on the stack of open dialogs. `start_dialog` stops the routine
//! ([`Need::Dialog`]) until the host gives an event: the interface when a user presses a
//! button, or, without one, the events listed in `CADCRAFT_DCL_SCRIPT` (`key[=value];…`), then
//! Cancel. Each event runs the tile's action (`action_tile`) and the dialog waits again until
//! `done_dialog` closes it; `start_dialog` then returns the status.

use std::collections::{HashMap, VecDeque};

use super::LispError;
use super::eval::{Ctx, Flow, Need};
use super::value::{Sym, Value};

type FR = Result<Flow, LispError>;

/// A tile of a resolved dialog.
#[derive(Clone, Debug, Default)]
pub struct Tile {
    /// The primitive it is (`button`, `row`, `edit_box`…).
    pub kind: String,
    pub attrs: HashMap<String, String>,
    pub children: Vec<Tile>,
}

impl Tile {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.get(name).map(|s| s.as_str())
    }
    pub fn key(&self) -> Option<&str> {
        self.attr("key")
    }
    pub fn label(&self) -> &str {
        self.attr("label").unwrap_or("")
    }
    pub fn flag(&self, name: &str) -> bool {
        self.attr(name).is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }
    pub fn num(&self, name: &str) -> Option<f64> {
        self.attr(name).and_then(|v| v.trim().parse().ok())
    }
    fn find(&self, key: &str) -> Option<&Tile> {
        if self.key() == Some(key) {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(key))
    }
}

/// One drawing step of an image tile (`fill_image`, `vector_image`).
#[derive(Clone, Debug)]
pub enum ImageOp {
    Fill { x: i32, y: i32, w: i32, h: i32, color: i32 },
    Vector { x1: i32, y1: i32, x2: i32, y2: i32, color: i32 },
}

/// What the user did in a dialog: pressed (or changed) a tile.
#[derive(Clone, Debug)]
pub struct DclEvent {
    pub key: String,
    /// The tile's new value (an edit box's text, a list's index…); `None` keeps it.
    pub value: Option<String>,
}

/// An open dialog.
#[derive(Clone, Debug, Default)]
pub struct Dialog {
    pub name: String,
    pub root: Tile,
    pub values: HashMap<String, String>,
    pub actions: HashMap<String, String>,
    pub modes: HashMap<String, i32>,
    pub lists: HashMap<String, Vec<String>>,
    pub images: HashMap<String, Vec<ImageOp>>,
    pub client: HashMap<String, String>,
    /// A radio button's cluster.
    pub parent: HashMap<String, String>,
    pub done: Option<i32>,
    pub started: bool,
    /// The event `start_dialog`'s next step takes (`None`: Cancel).
    pending: Option<DclEvent>,
    list_build: Option<(String, i32, usize)>,
    image_build: Option<String>,
}

impl Dialog {
    pub fn tile(&self, key: &str) -> Option<&Tile> {
        self.root.find(key)
    }
    pub fn value(&self, key: &str) -> String {
        self.values.get(key).cloned().unwrap_or_default()
    }
    /// Set a tile's value as `set_tile` does, keeping radio clusters and their buttons in step.
    pub fn set_value(&mut self, key: &str, val: &str) {
        let kind = self.tile(key).map(|t| t.kind.clone()).unwrap_or_default();
        if kind == "radio_button" {
            if let Some(cl) = self.parent.get(key).cloned() {
                if val == "1" {
                    self.select_radio(&cl, key);
                } else {
                    self.values.insert(key.to_string(), "0".into());
                    if self.value(&cl) == key {
                        self.values.insert(cl, String::new());
                    }
                }
                return;
            }
        }
        if kind.contains("radio_") {
            self.select_radio(key, val);
            return;
        }
        self.values.insert(key.to_string(), val.to_string());
    }
    fn select_radio(&mut self, cluster: &str, button: &str) {
        let members: Vec<String> = self.parent.iter().filter(|(_, c)| c.as_str() == cluster).map(|(k, _)| k.clone()).collect();
        for m in members {
            let on = m == button;
            self.values.insert(m, if on { "1".into() } else { "0".into() });
        }
        self.values.insert(cluster.to_string(), button.to_string());
    }
    /// Width and height of a tile in pixels (`dimx_tile`, `dimy_tile`).
    pub fn dims(&self, key: &str) -> (i32, i32) {
        let t = self.tile(key);
        let w = t.and_then(|t| t.num("width")).unwrap_or(10.0);
        let h = t.and_then(|t| t.num("height")).unwrap_or(1.0);
        ((w * CHAR_W).round() as i32, (h * CHAR_H).round() as i32)
    }
}

/// Pixels in a DCL character cell.
pub const CHAR_W: f64 = 7.0;
pub const CHAR_H: f64 = 13.0;

/// A definition as written: its base and what it adds.
#[derive(Clone, Debug)]
struct Def {
    base: String,
    attrs: Vec<(String, String)>,
    children: Vec<Def>,
}

/// The DCL state of a drawing's LISP.
#[derive(Debug, Default)]
pub struct DclState {
    files: HashMap<i32, HashMap<String, Def>>,
    next_id: i32,
    pub stack: Vec<Dialog>,
    /// Events for dialogs where no one can press a button.
    script: Option<VecDeque<String>>,
}

impl DclState {
    /// The next scripted event, or `None` when the script ran out.
    pub fn next_scripted(&mut self) -> Option<DclEvent> {
        let q = self.script.get_or_insert_with(|| {
            std::env::var("CADCRAFT_DCL_SCRIPT").unwrap_or_default().split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
        });
        let e = q.pop_front()?;
        Some(match e.split_once('=') {
            Some((k, v)) => DclEvent { key: k.trim().to_string(), value: Some(v.to_string()) },
            None => DclEvent { key: e, value: None },
        })
    }
    /// Give the open dialog its next event (`None`: Cancel).
    pub fn give(&mut self, ev: Option<DclEvent>) {
        if let Some(d) = self.stack.last_mut() {
            d.pending = ev;
        }
    }
    pub fn top(&self) -> Option<&Dialog> {
        self.stack.last()
    }
    pub fn top_mut(&mut self) -> Option<&mut Dialog> {
        self.stack.last_mut()
    }
}

fn trace() -> bool {
    std::env::var_os("CADCRAFT_DCL_TRACE").is_some()
}

// ---------------------------------------------------------------- parsing

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Name(String),
    Str(String),
    Num(String),
    P(char),
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else if ch == '"' {
            i += 1;
            let mut s = String::new();
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                    s.push(match c[i] {
                        'n' => '\n',
                        't' => '\t',
                        o => o,
                    });
                } else {
                    s.push(c[i]);
                }
                i += 1;
            }
            if i >= c.len() {
                return Err("unterminated string".into());
            }
            i += 1;
            out.push(Tok::Str(s));
        } else if ch.is_ascii_alphabetic() || ch == '_' || ch == '@' {
            let st = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_' || c[i] == '@') {
                i += 1;
            }
            out.push(Tok::Name(c[st..i].iter().collect()));
        } else if ch.is_ascii_digit() || ch == '-' || ch == '.' || ch == '+' {
            let st = i;
            i += 1;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.' || c[i] == 'e' || c[i] == 'E') {
                i += 1;
            }
            out.push(Tok::Num(c[st..i].iter().collect()));
        } else if "{}:;=".contains(ch) {
            out.push(Tok::P(ch));
            i += 1;
        } else {
            return Err(format!("unexpected character '{ch}'"));
        }
    }
    Ok(out)
}

struct Parser {
    t: Vec<Tok>,
    p: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.p)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.t.get(self.p).cloned();
        self.p += 1;
        t
    }
    fn eat(&mut self, ch: char) -> bool {
        if self.peek() == Some(&Tok::P(ch)) {
            self.p += 1;
            true
        } else {
            false
        }
    }
    fn name(&mut self) -> Result<String, String> {
        match self.next() {
            Some(Tok::Name(n)) => Ok(n),
            other => Err(format!("expected a name, found {other:?}")),
        }
    }
    fn file(&mut self, defs: &mut HashMap<String, Def>) -> Result<(), String> {
        while self.peek().is_some() {
            if self.eat(';') {
                continue;
            }
            let n = self.name()?;
            if n.starts_with('@') {
                // @include "file"; — the standard prototypes are built in.
                self.next();
                self.eat(';');
                continue;
            }
            if !self.eat(':') {
                return Err(format!("expected ':' after {n}"));
            }
            let base = self.name()?;
            let mut d = Def { base, attrs: Vec::new(), children: Vec::new() };
            if self.eat('{') {
                self.body(&mut d)?;
            }
            self.eat(';');
            defs.insert(n, d);
        }
        Ok(())
    }
    fn body(&mut self, d: &mut Def) -> Result<(), String> {
        loop {
            match self.peek().cloned() {
                None => return Err("missing '}'".into()),
                Some(Tok::P('}')) => {
                    self.p += 1;
                    return Ok(());
                }
                Some(Tok::P(';')) => self.p += 1,
                Some(Tok::P(':')) => {
                    self.p += 1;
                    let base = self.name()?;
                    let mut c = Def { base, attrs: Vec::new(), children: Vec::new() };
                    if self.eat('{') {
                        self.body(&mut c)?;
                    }
                    self.eat(';');
                    d.children.push(c);
                }
                Some(Tok::Name(n)) => {
                    self.p += 1;
                    if self.eat('=') {
                        let v = match self.next() {
                            Some(Tok::Str(s)) | Some(Tok::Num(s)) | Some(Tok::Name(s)) => s,
                            other => return Err(format!("bad value for {n}: {other:?}")),
                        };
                        if !self.eat(';') {
                            return Err(format!("expected ';' after {n}"));
                        }
                        d.attrs.push((n.to_ascii_lowercase(), v));
                    } else {
                        // A prototype used by name: `spacer;`, `ok_cancel;`.
                        self.eat(';');
                        d.children.push(Def { base: n, attrs: Vec::new(), children: Vec::new() });
                    }
                }
                Some(other) => return Err(format!("unexpected {other:?}")),
            }
        }
    }
}

fn parse(src: &str) -> Result<HashMap<String, Def>, String> {
    let mut p = Parser { t: lex(src)?, p: 0 };
    let mut defs = HashMap::new();
    p.file(&mut defs)?;
    Ok(defs)
}

const PRIMITIVES: &[&str] = &[
    "dialog",
    "row",
    "column",
    "boxed_row",
    "boxed_column",
    "radio_row",
    "radio_column",
    "boxed_radio_row",
    "boxed_radio_column",
    "button",
    "edit_box",
    "list_box",
    "popup_list",
    "radio_button",
    "toggle",
    "text",
    "text_part",
    "concatenation",
    "paragraph",
    "image",
    "image_button",
    "slider",
    "spacer",
    "tile",
    "cluster",
    "errtile",
];

const BASE_DCL: &str = r#"
ok_button : button { label = "OK"; key = "accept"; is_default = true; width = 12; fixed_width = true; }
cancel_button : button { label = "Cancel"; key = "cancel"; is_cancel = true; width = 12; fixed_width = true; }
help_button : button { label = "Help"; key = "help"; width = 12; fixed_width = true; }
info_button : button { label = "Info..."; key = "info"; width = 12; fixed_width = true; }
default_button : button { is_default = true; }
retirement_button : button { is_cancel = true; }
errtile_proto : text { key = "error"; width = 30; }
ok_only : row { alignment = centered; fixed_width = true; : ok_button { } }
ok_cancel : row { alignment = centered; fixed_width = true; : ok_button { } : cancel_button { } }
ok_cancel_help : row { alignment = centered; fixed_width = true; : ok_button { } : cancel_button { } : help_button { } }
ok_cancel_help_info : row { alignment = centered; fixed_width = true; : ok_button { } : cancel_button { } : help_button { } : info_button { } }
ok_cancel_help_errtile : column { : ok_cancel_help { } : errtile_proto { } }
spacer_0 : spacer { width = 0; height = 0; }
spacer_1 : spacer { width = 1; height = 1; }
image_block : image { }
edit12_box : edit_box { edit_width = 12; }
"#;

fn base_defs() -> HashMap<String, Def> {
    let mut d = parse(BASE_DCL).unwrap_or_default();
    if let Some(e) = d.remove("errtile_proto") {
        d.insert("errtile".into(), e);
    }
    d
}

fn resolve(def: &Def, defs: &HashMap<String, Def>, base: &HashMap<String, Def>, depth: u32) -> Result<Tile, String> {
    if depth > 40 {
        return Err("prototypes nest too deep".into());
    }
    let mut t = if let Some(p) = defs.get(&def.base).or_else(|| base.get(&def.base)) {
        resolve(p, defs, base, depth + 1)?
    } else if PRIMITIVES.contains(&def.base.as_str()) {
        Tile { kind: def.base.clone(), ..Default::default() }
    } else {
        return Err(format!("unknown tile {}", def.base));
    };
    for (k, v) in &def.attrs {
        t.attrs.insert(k.clone(), v.clone());
    }
    for c in &def.children {
        t.children.push(resolve(c, defs, base, depth + 1)?);
    }
    Ok(t)
}

fn index_tiles(t: &Tile, cluster: Option<&str>, d: &mut Dialog) {
    if let Some(k) = t.key() {
        if let Some(v) = t.attr("value") {
            d.values.insert(k.to_string(), v.to_string());
        }
        if t.kind == "radio_button" {
            if let Some(c) = cluster {
                d.parent.insert(k.to_string(), c.to_string());
            }
        }
    }
    let cl = if t.kind.contains("radio_") && t.kind != "radio_button" { t.key().or(Some("")) } else { cluster };
    for c in &t.children {
        index_tiles(c, cl, d);
    }
}

// ---------------------------------------------------------------- built-ins

fn s(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.to_string()),
        _ => None,
    }
}
fn n(v: &Value) -> Option<i32> {
    v.as_number().map(|x| x as i32)
}
fn arg(a: &[Value], i: usize) -> Value {
    a.get(i).cloned().unwrap_or_default()
}
fn need(a: &[Value], min: usize) -> Result<(), LispError> {
    if a.len() < min { Err(LispError::new("too few arguments")) } else { Ok(()) }
}
fn ok(v: Value) -> FR {
    Ok(Flow::Value(v))
}

#[cfg(not(target_arch = "wasm32"))]
fn read_file(path: &str) -> Option<String> {
    super::builtins::read_text_file(path)
}
#[cfg(target_arch = "wasm32")]
fn read_file(_path: &str) -> Option<String> {
    None
}

/// `(load_dialog file)`: a positive id, or a negative number when the file can't be read.
pub fn load_dialog(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 1)?;
    let Some(path) = s(&a[0]) else { return Err(LispError::bad_arg("stringp", &a[0])) };
    let text = read_file(&path).or_else(|| if path.to_ascii_lowercase().ends_with(".dcl") { None } else { read_file(&format!("{path}.dcl")) });
    let Some(text) = text else { return ok(Value::Int(-1)) };
    match parse(&text) {
        Ok(defs) => {
            ctx.env.dcl.next_id += 1;
            let id = ctx.env.dcl.next_id;
            ctx.env.dcl.files.insert(id, defs);
            ok(Value::Int(id))
        }
        Err(e) => {
            ctx.env.print(&format!("\nDCL error in {path}: {e}"));
            ok(Value::Int(-1))
        }
    }
}

/// `(unload_dialog id)`.
pub fn unload_dialog(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 1)?;
    if let Some(id) = n(&a[0]) {
        ctx.env.dcl.files.remove(&id);
    }
    ok(Value::Nil)
}

/// `(new_dialog name id [action [point]])`.
pub fn new_dialog(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 2)?;
    let (Some(name), Some(id)) = (s(&a[0]), n(&a[1])) else { return ok(Value::Nil) };
    let Some(defs) = ctx.env.dcl.files.get(&id) else { return ok(Value::Nil) };
    let Some(def) = defs.get(&name) else { return ok(Value::Nil) };
    let root = match resolve(def, defs, &base_defs(), 0) {
        Ok(t) if t.kind == "dialog" => t,
        Ok(_) => return ok(Value::Nil),
        Err(e) => {
            ctx.env.print(&format!("\nDCL error in dialog {name}: {e}"));
            return ok(Value::Nil);
        }
    };
    let mut d = Dialog { name, root, ..Default::default() };
    let root = d.root.clone();
    index_tiles(&root, None, &mut d);
    // A radio button that starts on gives its cluster its value.
    let on: Vec<(String, String)> = d.parent.iter().filter(|(k, _)| d.value(k) == "1").map(|(k, c)| (c.clone(), k.clone())).collect();
    for (c, k) in on {
        d.values.insert(c, k);
    }
    if let Some(act) = a.get(2).and_then(s) {
        d.actions.insert(String::new(), act);
    }
    ctx.env.dcl.stack.push(d);
    ok(Value::t())
}

/// The dialog the tile functions work on.
fn cur<'a>(ctx: &'a mut Ctx<'_>) -> Option<&'a mut Dialog> {
    ctx.env.dcl.stack.last_mut()
}

/// `(start_dialog)`: wait for the user until `done_dialog`; its status.
pub fn start_dialog(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    let _ = a;
    let tr = trace();
    let Some(d) = cur(ctx) else { return ok(Value::Nil) };
    if d.started {
        return ok(Value::Nil);
    }
    d.started = true;
    let dump = if tr { Some(dump(d)) } else { None };
    if let Some(t) = dump {
        ctx.env.print(&t);
    }
    after(ctx, Vec::new())
}

/// The next step once the dialog has an event: run its action, then wait again (`_DCL-AFTER`).
pub fn step(ctx: &mut Ctx<'_>, _a: Vec<Value>) -> FR {
    let tr = trace();
    let Some(d) = cur(ctx) else { return ok(Value::Nil) };
    let ev = d.pending.take();
    let Some(ev) = ev else {
        // Cancel: the cancel tile's action, else status 0; closed in any case.
        let act = d.actions.get("cancel").cloned();
        if tr {
            ctx.env.print("\n[DCL] Cancel");
        }
        let mut forms = Vec::new();
        if let Some(act) = act {
            set_vars(ctx, "cancel", "", 1);
            forms = super::read::read_all(&act).unwrap_or_default();
        }
        forms.push(Value::list(vec![Value::sym("_DCL-AFTER"), Value::t()]));
        return Ok(Flow::Forms(forms));
    };
    let key = ev.key.clone();
    let tile = d.tile(&key).cloned();
    if tile.is_none() {
        if tr {
            ctx.env.print(&format!("\n[DCL] no tile {key}"));
        }
        return after(ctx, Vec::new());
    }
    let tile = tile.unwrap_or_default();
    if let Some(v) = &ev.value {
        d.set_value(&key, v);
    } else if tile.kind == "radio_button" {
        d.set_value(&key, "1");
    } else if tile.kind == "toggle" {
        let nv = if d.value(&key) == "1" { "0" } else { "1" };
        d.set_value(&key, nv);
    }
    let mut akey = key.clone();
    let mut val = d.value(&key);
    let mut act = d.actions.get(&key).cloned();
    if act.is_none() && tile.kind == "radio_button" {
        if let Some(cl) = d.parent.get(&key).cloned() {
            if let Some(ca) = d.actions.get(&cl).cloned() {
                act = Some(ca);
                val = key.clone();
                akey = cl;
            }
        }
    }
    if act.is_none() {
        act = d.actions.get("").cloned().filter(|_| matches!(tile.kind.as_str(), "button" | "image_button"));
    }
    let default_done = if tile.flag("is_cancel") || key == "cancel" {
        Some(0)
    } else if tile.flag("is_default") || key == "accept" {
        Some(1)
    } else {
        None
    };
    if tr {
        ctx.env.print(&format!(
            "\n[DCL] {} {key}{}",
            if ev.value.is_some() { "set" } else { "press" },
            ev.value.as_ref().map(|v| format!("={v}")).unwrap_or_default()
        ));
    }
    let mut forms = Vec::new();
    match act {
        Some(act) => {
            set_vars(ctx, &akey, &val, 1);
            match super::read::read_all(&act) {
                Ok(f) => forms = f,
                Err(e) => ctx.env.print(&format!("\nDCL action error ({akey}): {}", e.msg)),
            }
        }
        None => {
            if let (Some(st), Some(d)) = (default_done, cur(ctx)) {
                d.done = Some(st);
            }
        }
    }
    forms.push(Value::list(vec![Value::sym("_DCL-AFTER")]));
    Ok(Flow::Forms(forms))
}

fn set_vars(ctx: &mut Ctx<'_>, key: &str, val: &str, reason: i32) {
    let data = cur(ctx).and_then(|d| d.client.get(key).cloned()).unwrap_or_default();
    ctx.env.set(&Sym::new("$KEY"), Value::str(key));
    ctx.env.set(&Sym::new("$VALUE"), Value::str(val));
    ctx.env.set(&Sym::new("$REASON"), Value::Int(reason));
    ctx.env.set(&Sym::new("$DATA"), Value::str(&data));
    ctx.env.set(&Sym::new("$X"), Value::Int(0));
    ctx.env.set(&Sym::new("$Y"), Value::Int(0));
}

/// `(_DCL-AFTER [cancelled])`: the dialog's status once it is done, else wait for the next event.
pub fn after(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    let forced = a.first().is_some_and(|v| !v.is_nil());
    let tr = trace();
    let Some(d) = cur(ctx) else { return ok(Value::Nil) };
    if forced && d.done.is_none() {
        d.done = Some(0);
    }
    if let Some(st) = d.done {
        let name = d.name.clone();
        ctx.env.dcl.stack.pop();
        if tr {
            ctx.env.print(&format!("\n[DCL] {name} closed, status {st}"));
        }
        return ok(Value::Int(st));
    }
    let f = super::eval::lookup(ctx.env, &Sym::new("_DCL-STEP"));
    Ok(Flow::WaitThen(Need::Dialog, f, Vec::new()))
}

/// `(done_dialog [status])`.
pub fn done_dialog(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    let st = a.first().and_then(n).unwrap_or(1);
    if let Some(d) = cur(ctx) {
        d.done = Some(st);
    }
    ok(Value::list(vec![Value::Int(100), Value::Int(100)]))
}

/// `(term_dialog)`: close every open dialog.
pub fn term_dialog(ctx: &mut Ctx<'_>, _a: Vec<Value>) -> FR {
    for d in &mut ctx.env.dcl.stack {
        d.done.get_or_insert(0);
    }
    ok(Value::Nil)
}

pub fn action_tile(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 2)?;
    let (Some(k), Some(act)) = (s(&a[0]), s(&a[1])) else { return ok(Value::Nil) };
    match cur(ctx) {
        Some(d) => {
            d.actions.insert(k, act);
            ok(Value::t())
        }
        None => ok(Value::Nil),
    }
}

pub fn set_tile(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 2)?;
    let (Some(k), Some(v)) = (s(&a[0]), s(&a[1])) else { return ok(Value::Nil) };
    if let Some(d) = cur(ctx) {
        d.set_value(&k, &v);
    }
    ok(Value::str(&v))
}

pub fn get_tile(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 1)?;
    let Some(k) = s(&a[0]) else { return ok(Value::Nil) };
    match cur(ctx) {
        Some(d) if d.tile(&k).is_some() || d.values.contains_key(&k) => ok(Value::str(&d.value(&k))),
        _ => ok(Value::Nil),
    }
}

pub fn mode_tile(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 2)?;
    if let (Some(k), Some(m), Some(d)) = (s(&a[0]), n(&a[1]), cur(ctx)) {
        d.modes.insert(k, m);
    }
    ok(Value::Nil)
}

pub fn get_attr(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 2)?;
    let (Some(k), Some(at)) = (s(&a[0]), s(&a[1])) else { return ok(Value::Nil) };
    let v = cur(ctx).and_then(|d| d.tile(&k).and_then(|t| t.attr(&at.to_ascii_lowercase()).map(String::from)));
    ok(v.map(|v| Value::str(&v)).unwrap_or_default())
}

pub fn client_data_tile(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 2)?;
    if let (Some(k), Some(v), Some(d)) = (s(&a[0]), s(&a[1]), cur(ctx)) {
        d.client.insert(k, v);
    }
    ok(Value::Nil)
}

pub fn start_list(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 1)?;
    let Some(k) = s(&a[0]) else { return ok(Value::Nil) };
    let op = a.get(1).and_then(n).unwrap_or(3);
    let idx = a.get(2).and_then(n).unwrap_or(0).max(0) as usize;
    let Some(d) = cur(ctx) else { return ok(Value::Nil) };
    if op == 3 {
        d.lists.insert(k.clone(), Vec::new());
    }
    d.list_build = Some((k.clone(), op, idx));
    ok(Value::str(&k))
}

pub fn add_list(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 1)?;
    let Some(item) = s(&a[0]) else { return ok(Value::Nil) };
    let Some(d) = cur(ctx) else { return ok(Value::Nil) };
    let Some((k, op, idx)) = d.list_build.clone() else { return ok(Value::Nil) };
    let l = d.lists.entry(k.clone()).or_default();
    if op == 1 {
        if let Some(x) = l.get_mut(idx) {
            *x = item.clone();
        }
        d.list_build = Some((k, op, idx + 1));
    } else {
        l.push(item.clone());
    }
    ok(Value::str(&item))
}

pub fn end_list(ctx: &mut Ctx<'_>, _a: Vec<Value>) -> FR {
    if let Some(d) = cur(ctx) {
        d.list_build = None;
    }
    ok(Value::Nil)
}

pub fn start_image(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 1)?;
    let Some(k) = s(&a[0]) else { return ok(Value::Nil) };
    let Some(d) = cur(ctx) else { return ok(Value::Nil) };
    d.images.insert(k.clone(), Vec::new());
    d.image_build = Some(k.clone());
    ok(Value::str(&k))
}

fn push_op(ctx: &mut Ctx<'_>, op: ImageOp) {
    if let Some(d) = cur(ctx) {
        if let Some(k) = d.image_build.clone() {
            let v = d.images.entry(k).or_default();
            if v.len() < 20_000 {
                v.push(op);
            }
        }
    }
}

fn ints(a: &[Value], cnt: usize) -> Result<Vec<i32>, LispError> {
    need(a, cnt)?;
    a.iter().take(cnt).map(|v| n(v).ok_or_else(|| LispError::bad_arg("numberp", v))).collect()
}

pub fn fill_image(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    let v = ints(&a, 5)?;
    push_op(ctx, ImageOp::Fill { x: v[0], y: v[1], w: v[2], h: v[3], color: v[4] });
    ok(Value::Int(v[4]))
}

pub fn vector_image(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    let v = ints(&a, 5)?;
    push_op(ctx, ImageOp::Vector { x1: v[0], y1: v[1], x2: v[2], y2: v[3], color: v[4] });
    ok(Value::Int(v[4]))
}

pub fn slide_image(_ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 5)?;
    ok(arg(&a, 4))
}

pub fn end_image(ctx: &mut Ctx<'_>, _a: Vec<Value>) -> FR {
    if let Some(d) = cur(ctx) {
        d.image_build = None;
    }
    ok(Value::Nil)
}

pub fn dimx_tile(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 1)?;
    let Some(k) = s(&a[0]) else { return ok(Value::Nil) };
    ok(cur(ctx).filter(|d| d.tile(&k).is_some()).map(|d| Value::Int(d.dims(&k).0)).unwrap_or_default())
}

pub fn dimy_tile(ctx: &mut Ctx<'_>, a: Vec<Value>) -> FR {
    need(&a, 1)?;
    let Some(k) = s(&a[0]) else { return ok(Value::Nil) };
    ok(cur(ctx).filter(|d| d.tile(&k).is_some()).map(|d| Value::Int(d.dims(&k).1)).unwrap_or_default())
}

/// `(vl-filename-mktemp [pattern [dir [ext]]])`: a file name not yet used.
pub fn vl_filename_mktemp(a: &[Value]) -> Result<Value, LispError> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let pat = a.first().and_then(s).unwrap_or_else(|| "$VL~~".into());
    let pat_path = std::path::Path::new(&pat);
    let (mut stem, mut pext) = (
        pat_path.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default(),
        pat_path.extension().map(|x| format!(".{}", x.to_string_lossy())).unwrap_or_default(),
    );
    if stem.is_empty() {
        stem = "$VL~~".into();
    }
    let dir = a
        .get(1)
        .and_then(s)
        .map(std::path::PathBuf::from)
        .or_else(|| pat_path.parent().filter(|p| !p.as_os_str().is_empty()).map(|p| p.to_path_buf()))
        .unwrap_or_else(std::env::temp_dir);
    if let Some(e) = a.get(2).and_then(s) {
        pext = e;
    }
    for _ in 0..1000 {
        let i = N.fetch_add(1, Ordering::Relaxed) % 1000;
        let p = dir.join(format!("{stem}{:03x}{}", i, pext));
        if !p.exists() {
            return Ok(Value::str(&p.to_string_lossy()));
        }
    }
    Ok(Value::Nil)
}

/// A text picture of a dialog, for scripted runs (`CADCRAFT_DCL_TRACE`).
pub fn dump(d: &Dialog) -> String {
    let mut out = format!("\n[DCL] dialog {}  \"{}\"", d.name, d.root.label());
    fn walk(t: &Tile, d: &Dialog, depth: usize, out: &mut String) {
        let pad = "  ".repeat(depth);
        let key = t.key().unwrap_or("");
        let mut line = format!("\n[DCL] {pad}{}", t.kind);
        if !key.is_empty() {
            line.push_str(&format!(" [{key}]"));
        }
        if !t.label().is_empty() {
            line.push_str(&format!(" \"{}\"", t.label()));
        }
        if !key.is_empty() {
            let v = d.value(key);
            if !v.is_empty() {
                line.push_str(&format!(" = {v}"));
            }
            if d.actions.contains_key(key) {
                line.push_str(" (action)");
            }
            if let Some(ops) = d.images.get(key) {
                line.push_str(&format!(" <image {} ops>", ops.len()));
            }
            if let Some(l) = d.lists.get(key) {
                line.push_str(&format!(" list{l:?}"));
            }
        }
        out.push_str(&line);
        for c in &t.children {
            walk(c, d, depth + 1, out);
        }
    }
    for c in &d.root.children {
        walk(c, d, 1, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_ok_cancel() {
        let defs = parse(r#"t : dialog { label = "T"; : edit_box { key = "e"; value = "5"; } ok_cancel; }"#).unwrap();
        let t = resolve(&defs["t"], &defs, &base_defs(), 0).unwrap();
        assert_eq!(t.children.len(), 2);
        assert_eq!(t.children[1].children[0].key(), Some("accept"));
    }
}
