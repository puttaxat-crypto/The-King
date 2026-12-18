//! v07: ActiveX (COM) objects of other programs for Visual LISP: `vlax-get-or-create-object`,
//! `vlax-create-object` and `vlax-get-object` give a routine a program such as Excel
//! ("Excel.Application"), and `vlax-get-property`, `vlax-put-property`, `vlax-invoke-method` (and
//! the `vla-` functions) call it through its IDispatch interface, so a routine can write a
//! schedule straight into a workbook.
//!
//! Only on Windows, and only where CADCraft lets routines start other programs (the desktop app,
//! or `CADCRAFT_LISP_EXTERNAL=1`; never an agent's confined session). Elsewhere the functions give
//! nil, as AutoCAD does when the program is not installed, and a routine falls back to its CSV
//! file.
//!
//! Values cross as AutoCAD's do: integers, reals, strings, T and `:vlax-true` / `:vlax-false`,
//! objects, and lists (a list of lists is a two-dimensional array, as Excel's `Range.Value`
//! takes and gives).

use std::sync::atomic::{AtomicBool, Ordering};

pub use cadcraft_com::Call;
use cadcraft_com::{Dispatch, Var};

use super::LispError;
use super::value::Value;

static ALLOWED: AtomicBool = AtomicBool::new(false);

/// Let routines start and drive other programs (the desktop app calls this at start).
pub fn allow_external_programs(on: bool) {
    ALLOWED.store(on, Ordering::Relaxed);
}

/// Whether routines may start or drive other programs here.
pub fn external_allowed() -> bool {
    if crate::file_access::current().is_some() {
        return false;
    }
    ALLOWED.load(Ordering::Relaxed) || std::env::var("CADCRAFT_LISP_EXTERNAL").is_ok_and(|v| v == "1")
}

/// A COM object of another program, released when the last LISP value holding it goes.
#[derive(Debug, PartialEq)]
pub struct ComObj {
    obj: Dispatch,
    /// The ProgID it was made from, or the property it was read from, for printing.
    pub name: String,
}

impl ComObj {
    pub fn printed(&self) -> String {
        format!("#<VLA-OBJECT {} {:016x}>", self.name, self.obj.id())
    }
}

fn com_error(msg: impl std::fmt::Display) -> LispError {
    LispError::new(format!("ActiveX Server returned the error: {msg}"))
}

/// The program's object by its ProgID, or None when it isn't installed or can't start.
pub fn create(progid: &str, existing: bool, new: bool) -> Option<ComObj> {
    Dispatch::create(progid, existing, new).map(|obj| ComObj { obj, name: progid.to_string() })
}

/// Gets a property, puts one or calls a method of another program's object.
pub fn call(o: &ComObj, name: &str, how: Call, args: &[Value]) -> Result<Value, LispError> {
    let args = args.iter().map(to_var).collect::<Result<Vec<_>, _>>()?;
    let out = o.obj.call(name, how, &args).map_err(com_error)?;
    Ok(from_var(out, name))
}

fn to_var(v: &Value) -> Result<Var, LispError> {
    Ok(match v {
        Value::Nil => Var::Empty,
        Value::Int(i) => Var::Int(*i),
        Value::Real(r) => Var::Real(*r),
        Value::Str(s) => Var::Str(s.to_string()),
        Value::Sym(s) if s.name().eq_ignore_ascii_case(":VLAX-FALSE") => Var::Bool(false),
        Value::Sym(s) if s.name().eq_ignore_ascii_case(":VLAX-NULL") => Var::Null,
        Value::Sym(s) if s.name().eq_ignore_ascii_case(":VLAX-TRUE") || s.name().eq_ignore_ascii_case("T") => Var::Bool(true),
        Value::Vla(o) => match &**o {
            super::vla::Vla::Com(c) => Var::Obj(c.obj.clone()),
            _ => return Err(com_error("an AutoCAD object can't be passed to another program")),
        },
        Value::Cons(_) => {
            let items = v.to_vec();
            if items.iter().all(|r| matches!(r, Value::Cons(_))) {
                // A list of lists: a table, by rows.
                Var::Array2(items.iter().map(|r| r.to_vec().iter().map(to_var).collect::<Result<Vec<_>, _>>()).collect::<Result<Vec<_>, _>>()?)
            } else {
                Var::Array(items.iter().map(to_var).collect::<Result<Vec<_>, _>>()?)
            }
        }
        other => return Err(LispError::bad_arg("variantp", other)),
    })
}

fn from_var(v: Var, name: &str) -> Value {
    match v {
        Var::Empty | Var::Null => Value::Nil,
        Var::Bool(true) => Value::sym(":VLAX-TRUE"),
        Var::Bool(false) => Value::sym(":VLAX-FALSE"),
        Var::Int(i) => Value::Int(i),
        Var::Real(r) => Value::Real(r),
        Var::Str(s) => Value::str(&s),
        Var::Obj(obj) => super::vla::com_value(ComObj { obj, name: name.to_string() }),
        Var::Array(items) => Value::list(items.into_iter().map(|x| from_var(x, name)).collect::<Vec<_>>()),
        Var::Array2(rows) => {
            Value::list(rows.into_iter().map(|r| Value::list(r.into_iter().map(|x| from_var(x, name)).collect::<Vec<_>>())).collect::<Vec<_>>())
        }
    }
}
