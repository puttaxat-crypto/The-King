//! v07: calls another Windows program (Excel and the like) through its COM IDispatch interface,
//! for Visual LISP's `vlax-get-or-create-object` and `vlax-get-property`, `vlax-put-property` and
//! `vlax-invoke-method`. Values cross as [`Var`]. On other systems nothing is reachable:
//! [`Dispatch::create`] gives `None`.

/// A value passed to or from another program.
#[derive(Clone, Debug, PartialEq)]
pub enum Var {
    Empty,
    Null,
    Bool(bool),
    Int(i32),
    Real(f64),
    Str(String),
    Obj(Dispatch),
    /// A one-dimensional array.
    Array(Vec<Var>),
    /// A two-dimensional array, by rows (Excel's `Range.Value`).
    Array2(Vec<Vec<Var>>),
}

/// How a member is called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Get,
    Put,
    Method,
}

/// An object of another program, released when the last copy goes.
pub struct Dispatch {
    #[cfg_attr(not(windows), allow(dead_code))]
    ptr: usize,
}

// COM objects made here are apartment-threaded; CADCraft only uses them from the thread that runs
// the LISP routine, which made them. A session (with its LISP values) moves between threads only
// as a whole, between routines.
unsafe impl Send for Dispatch {}
unsafe impl Sync for Dispatch {}

impl std::fmt::Debug for Dispatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Dispatch({:#x})", self.ptr)
    }
}

impl PartialEq for Dispatch {
    fn eq(&self, o: &Self) -> bool {
        self.ptr == o.ptr
    }
}

impl Dispatch {
    /// A number that tells objects apart, for printing.
    pub fn id(&self) -> usize {
        self.ptr
    }

    /// The program's object by its ProgID ("Excel.Application"): the running one if `existing`
    /// and there is one, else a new one if `new`. `None` when the program isn't installed.
    pub fn create(progid: &str, existing: bool, new: bool) -> Option<Dispatch> {
        imp::create(progid, existing, new)
    }

    /// Gets a property, puts one (the value last in `args`) or calls a method. The error is the
    /// program's own description where it gives one.
    pub fn call(&self, name: &str, how: Call, args: &[Var]) -> Result<Var, String> {
        imp::call(self, name, how, args)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Call, Dispatch, Var};
    pub fn create(_progid: &str, _existing: bool, _new: bool) -> Option<Dispatch> {
        None
    }
    pub fn call(_o: &Dispatch, name: &str, _how: Call, _args: &[Var]) -> Result<Var, String> {
        Err(format!("unknown name: {name}"))
    }
    impl Clone for Dispatch {
        fn clone(&self) -> Self {
            Dispatch { ptr: self.ptr }
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Call, Dispatch, Var};
    use std::ffi::c_void;

    type HRESULT = i32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GUID {
        d1: u32,
        d2: u16,
        d3: u16,
        d4: [u8; 8],
    }
    const IID_NULL: GUID = GUID { d1: 0, d2: 0, d3: 0, d4: [0; 8] };
    // {00020400-0000-0000-C000-000000000046}
    const IID_IDISPATCH: GUID = GUID { d1: 0x0002_0400, d2: 0, d3: 0, d4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
    // {00000000-0000-0000-C000-000000000046}
    const IID_IUNKNOWN: GUID = GUID { d1: 0, d2: 0, d3: 0, d4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };

    #[repr(C)]
    struct IDispatchVtbl {
        query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_type_info_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
        get_type_info: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> HRESULT,
        get_ids_of_names: unsafe extern "system" fn(*mut c_void, *const GUID, *const *const u16, u32, u32, *mut i32) -> HRESULT,
        invoke: unsafe extern "system" fn(*mut c_void, i32, *const GUID, u32, u16, *mut DISPPARAMS, *mut VARIANT, *mut EXCEPINFO, *mut u32) -> HRESULT,
    }

    /// VARIANT on 64-bit Windows: 24 bytes, the value in the last 16.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VARIANT {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        data: [u64; 2],
    }

    #[repr(C)]
    struct DISPPARAMS {
        rgvarg: *mut VARIANT,
        rgdispid_named_args: *mut i32,
        c_args: u32,
        c_named_args: u32,
    }

    #[repr(C)]
    struct EXCEPINFO {
        w_code: u16,
        w_reserved: u16,
        bstr_source: *mut u16,
        bstr_description: *mut u16,
        bstr_help_file: *mut u16,
        dw_help_context: u32,
        pv_reserved: *mut c_void,
        pfn_deferred_fill_in: *mut c_void,
        scode: i32,
    }

    #[repr(C)]
    struct SAFEARRAYBOUND {
        c_elements: u32,
        l_lbound: i32,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HRESULT;
        fn CLSIDFromProgID(progid: *const u16, clsid: *mut GUID) -> HRESULT;
        fn CoCreateInstance(clsid: *const GUID, outer: *mut c_void, ctx: u32, iid: *const GUID, out: *mut *mut c_void) -> HRESULT;
    }
    #[link(name = "oleaut32")]
    unsafe extern "system" {
        fn GetActiveObject(clsid: *const GUID, reserved: *mut c_void, out: *mut *mut c_void) -> HRESULT;
        fn SysAllocStringLen(s: *const u16, len: u32) -> *mut u16;
        fn SysFreeString(s: *mut u16);
        fn SysStringLen(s: *const u16) -> u32;
        fn VariantClear(v: *mut VARIANT) -> HRESULT;
        fn SafeArrayCreate(vt: u16, dims: u32, bounds: *const SAFEARRAYBOUND) -> *mut c_void;
        fn SafeArrayPutElement(sa: *mut c_void, idx: *const i32, v: *const c_void) -> HRESULT;
        fn SafeArrayGetElement(sa: *mut c_void, idx: *const i32, v: *mut c_void) -> HRESULT;
        fn SafeArrayGetDim(sa: *mut c_void) -> u32;
        fn SafeArrayGetLBound(sa: *mut c_void, dim: u32, out: *mut i32) -> HRESULT;
        fn SafeArrayGetUBound(sa: *mut c_void, dim: u32, out: *mut i32) -> HRESULT;
        fn SafeArrayGetVartype(sa: *mut c_void, vt: *mut u16) -> HRESULT;
    }

    const VT_EMPTY: u16 = 0;
    const VT_NULL: u16 = 1;
    const VT_I2: u16 = 2;
    const VT_I4: u16 = 3;
    const VT_R4: u16 = 4;
    const VT_R8: u16 = 5;
    const VT_CY: u16 = 6;
    const VT_DATE: u16 = 7;
    const VT_BSTR: u16 = 8;
    const VT_DISPATCH: u16 = 9;
    const VT_ERROR: u16 = 10;
    const VT_BOOL: u16 = 11;
    const VT_VARIANT: u16 = 12;
    const VT_UNKNOWN: u16 = 13;
    const VT_I1: u16 = 16;
    const VT_UI1: u16 = 17;
    const VT_UI2: u16 = 18;
    const VT_UI4: u16 = 19;
    const VT_I8: u16 = 20;
    const VT_UI8: u16 = 21;
    const VT_INT: u16 = 22;
    const VT_UINT: u16 = 23;
    const VT_ARRAY: u16 = 0x2000;
    const VT_BYREF: u16 = 0x4000;

    const DISPATCH_METHOD: u16 = 1;
    const DISPATCH_PROPERTYGET: u16 = 2;
    const DISPATCH_PROPERTYPUT: u16 = 4;
    const DISPID_PROPERTYPUT: i32 = -3;
    const DISP_E_MEMBERNOTFOUND: HRESULT = 0x8002_0003_u32 as i32;
    const DISP_E_EXCEPTION: HRESULT = 0x8002_0009_u32 as i32;
    const CLSCTX_SERVER: u32 = 0x1 | 0x4 | 0x10; // inproc, local, remote
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const LOCALE_USER_DEFAULT: u32 = 0x400;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn hr_text(hr: HRESULT) -> String {
        format!("0x{:08X}", hr as u32)
    }

    fn init() {
        // Once per thread; a second call (or one in another mode) is harmless.
        thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        DONE.with(|d| {
            if !d.get() {
                unsafe { CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED) };
                d.set(true);
            }
        });
    }


    unsafe fn vtbl(p: usize) -> &'static IDispatchVtbl {
        unsafe { &**(p as *const *const IDispatchVtbl) }
    }

    /// An IDispatch pointer from any interface pointer (whose reference it takes over).
    unsafe fn to_dispatch(unk: *mut c_void) -> Option<usize> {
        if unk.is_null() {
            return None;
        }
        let v = unsafe { vtbl(unk as usize) };
        let mut out: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { (v.query_interface)(unk, &IID_IDISPATCH, &mut out) };
        unsafe { (v.release)(unk) };
        (hr >= 0 && !out.is_null()).then_some(out as usize)
    }

    pub fn create(progid: &str, existing: bool, new: bool) -> Option<Dispatch> {
        init();
        let mut clsid = GUID { d1: 0, d2: 0, d3: 0, d4: [0; 8] };
        let w = wide(progid);
        if unsafe { CLSIDFromProgID(w.as_ptr(), &mut clsid) } < 0 {
            return None;
        }
        if existing {
            let mut unk: *mut c_void = std::ptr::null_mut();
            if unsafe { GetActiveObject(&clsid, std::ptr::null_mut(), &mut unk) } >= 0
                && let Some(p) = unsafe { to_dispatch(unk) }
            {
                return Some(Dispatch { ptr: p });
            }
        }
        if new {
            let mut unk: *mut c_void = std::ptr::null_mut();
            let hr = unsafe { CoCreateInstance(&clsid, std::ptr::null_mut(), CLSCTX_SERVER, &IID_IUNKNOWN, &mut unk) };
            if hr >= 0
                && let Some(p) = unsafe { to_dispatch(unk) }
            {
                return Some(Dispatch { ptr: p });
            }
        }
        None
    }

    impl Clone for Dispatch {
        fn clone(&self) -> Self {
            if self.ptr != 0 {
                unsafe { (vtbl(self.ptr).add_ref)(self.ptr as *mut c_void) };
            }
            Dispatch { ptr: self.ptr }
        }
    }

    impl Drop for Dispatch {
        fn drop(&mut self) {
            if self.ptr != 0 {
                unsafe { (vtbl(self.ptr).release)(self.ptr as *mut c_void) };
            }
        }
    }

    fn empty() -> VARIANT {
        VARIANT { vt: VT_EMPTY, r1: 0, r2: 0, r3: 0, data: [0; 2] }
    }

    fn bstr(s: &str) -> *mut u16 {
        let w: Vec<u16> = s.encode_utf16().collect();
        unsafe { SysAllocStringLen(w.as_ptr(), w.len() as u32) }
    }

    fn from_bstr(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let n = unsafe { SysStringLen(p) } as usize;
        String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
    }

    fn put_element(sa: *mut c_void, idx: &[i32], x: &Var) -> Result<(), String> {
        let mut e = to_variant(x)?;
        unsafe { SafeArrayPutElement(sa, idx.as_ptr(), (&raw const e).cast()) };
        unsafe { VariantClear(&mut e) };
        Ok(())
    }

    /// A value as a VARIANT the caller owns (VariantClear frees it).
    fn to_variant(v: &Var) -> Result<VARIANT, String> {
        let mut out = empty();
        match v {
            Var::Empty => {}
            Var::Null => out.vt = VT_NULL,
            Var::Int(i) => {
                out.vt = VT_I4;
                out.data[0] = *i as u32 as u64;
            }
            Var::Real(r) => {
                out.vt = VT_R8;
                out.data[0] = r.to_bits();
            }
            Var::Str(s) => {
                out.vt = VT_BSTR;
                out.data[0] = bstr(s) as u64;
            }
            Var::Bool(b) => {
                out.vt = VT_BOOL;
                out.data[0] = if *b { 0xFFFF } else { 0 };
            }
            Var::Obj(d) => {
                unsafe { (vtbl(d.ptr).add_ref)(d.ptr as *mut c_void) };
                out.vt = VT_DISPATCH;
                out.data[0] = d.ptr as u64;
            }
            Var::Array(items) => {
                let b = [SAFEARRAYBOUND { c_elements: items.len() as u32, l_lbound: 0 }];
                let sa = unsafe { SafeArrayCreate(VT_VARIANT, 1, b.as_ptr()) };
                if sa.is_null() {
                    return Err("out of memory".into());
                }
                out.vt = VT_ARRAY | VT_VARIANT;
                out.data[0] = sa as u64;
                for (i, x) in items.iter().enumerate() {
                    if let Err(e) = put_element(sa, &[i as i32], x) {
                        unsafe { VariantClear(&mut out) };
                        return Err(e);
                    }
                }
            }
            Var::Array2(rows) => {
                let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
                let b = [SAFEARRAYBOUND { c_elements: rows.len() as u32, l_lbound: 1 }, SAFEARRAYBOUND { c_elements: cols as u32, l_lbound: 1 }];
                let sa = unsafe { SafeArrayCreate(VT_VARIANT, 2, b.as_ptr()) };
                if sa.is_null() {
                    return Err("out of memory".into());
                }
                out.vt = VT_ARRAY | VT_VARIANT;
                out.data[0] = sa as u64;
                for (r, row) in rows.iter().enumerate() {
                    for (c, x) in row.iter().enumerate() {
                        if let Err(e) = put_element(sa, &[r as i32 + 1, c as i32 + 1], x) {
                            unsafe { VariantClear(&mut out) };
                            return Err(e);
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// A VARIANT the callee filled, as a value (the VARIANT still to be cleared).
    fn from_variant(v: &VARIANT) -> Var {
        let d = v.data[0];
        if v.vt & VT_BYREF != 0 {
            return Var::Empty;
        }
        if v.vt & VT_ARRAY != 0 {
            return array_value(d as *mut c_void);
        }
        match v.vt {
            VT_EMPTY => Var::Empty,
            VT_NULL => Var::Null,
            VT_I2 => Var::Int(i32::from(d as u16 as i16)),
            VT_I4 | VT_INT | VT_ERROR => Var::Int(d as u32 as i32),
            VT_I1 => Var::Int(i32::from(d as u8 as i8)),
            VT_UI1 => Var::Int(i32::from(d as u8)),
            VT_UI2 => Var::Int(i32::from(d as u16)),
            VT_UI4 | VT_UINT => i32::try_from(d as u32).map_or(Var::Real(f64::from(d as u32)), Var::Int),
            VT_I8 => i32::try_from(d as i64).map_or(Var::Real(d as i64 as f64), Var::Int),
            VT_UI8 => i32::try_from(d).map_or(Var::Real(d as f64), Var::Int),
            VT_R4 => Var::Real(f64::from(f32::from_bits(d as u32))),
            VT_R8 | VT_DATE => Var::Real(f64::from_bits(d)),
            VT_CY => Var::Real(d as i64 as f64 / 10_000.0),
            VT_BSTR => Var::Str(from_bstr(d as *const u16)),
            VT_BOOL => Var::Bool(d as u16 != 0),
            VT_DISPATCH | VT_UNKNOWN => {
                let p = d as *mut c_void;
                if p.is_null() {
                    return Var::Empty;
                }
                // A reference of our own for to_dispatch to take over; the VARIANT keeps its own.
                unsafe { (vtbl(p as usize).add_ref)(p) };
                match unsafe { to_dispatch(p) } {
                    Some(q) => Var::Obj(Dispatch { ptr: q }),
                    None => Var::Empty,
                }
            }
            _ => Var::Empty,
        }
    }

    fn array_value(sa: *mut c_void) -> Var {
        if sa.is_null() {
            return Var::Empty;
        }
        let dims = unsafe { SafeArrayGetDim(sa) };
        let mut vt = 0u16;
        unsafe { SafeArrayGetVartype(sa, &mut vt) };
        let bounds = |dim: u32| {
            let (mut lo, mut hi) = (0i32, -1i32);
            unsafe {
                SafeArrayGetLBound(sa, dim, &mut lo);
                SafeArrayGetUBound(sa, dim, &mut hi);
            }
            (lo, hi)
        };
        let element = |idx: &[i32]| -> Var {
            let mut e = empty();
            if vt == VT_VARIANT {
                unsafe { SafeArrayGetElement(sa, idx.as_ptr(), (&raw mut e).cast()) };
            } else {
                // A typed array: read the element into the value part.
                e.vt = vt;
                unsafe { SafeArrayGetElement(sa, idx.as_ptr(), (&raw mut e.data).cast()) };
            }
            let out = from_variant(&e);
            unsafe { VariantClear(&mut e) };
            out
        };
        match dims {
            1 => {
                let (lo, hi) = bounds(1);
                Var::Array((lo..=hi).map(|i| element(&[i])).collect())
            }
            2 => {
                let (rlo, rhi) = bounds(1);
                let (clo, chi) = bounds(2);
                Var::Array2((rlo..=rhi).map(|r| (clo..=chi).map(|c| element(&[r, c])).collect()).collect())
            }
            _ => Var::Empty,
        }
    }

    fn dispid(o: &Dispatch, name: &str) -> Result<i32, String> {
        let w = wide(name);
        let names = [w.as_ptr()];
        let mut id = 0i32;
        let hr = unsafe { (vtbl(o.ptr).get_ids_of_names)(o.ptr as *mut c_void, &IID_NULL, names.as_ptr(), 1, LOCALE_USER_DEFAULT, &mut id) };
        if hr < 0 {
            return Err(format!("unknown name: {name}"));
        }
        Ok(id)
    }

    pub fn call(o: &Dispatch, name: &str, how: Call, args: &[Var]) -> Result<Var, String> {
        init();
        let id = dispid(o, name)?;
        // IDispatch takes the arguments last first.
        let mut vargs: Vec<VARIANT> = Vec::with_capacity(args.len());
        for a in args.iter().rev() {
            match to_variant(a) {
                Ok(v) => vargs.push(v),
                Err(e) => {
                    for v in &mut vargs {
                        unsafe { VariantClear(v) };
                    }
                    return Err(e);
                }
            }
        }
        let mut named = DISPID_PROPERTYPUT;
        let mut params = DISPPARAMS {
            rgvarg: if vargs.is_empty() { std::ptr::null_mut() } else { vargs.as_mut_ptr() },
            rgdispid_named_args: if how == Call::Put { &mut named } else { std::ptr::null_mut() },
            c_args: vargs.len() as u32,
            c_named_args: u32::from(how == Call::Put),
        };
        let flags = match how {
            Call::Get | Call::Method => DISPATCH_PROPERTYGET | DISPATCH_METHOD,
            Call::Put => DISPATCH_PROPERTYPUT,
        };
        let mut result = empty();
        let mut ex: EXCEPINFO = unsafe { std::mem::zeroed() };
        let mut arg_err = 0u32;
        let res_ptr: *mut VARIANT = if how == Call::Put { std::ptr::null_mut() } else { &mut result };
        let hr = unsafe { (vtbl(o.ptr).invoke)(o.ptr as *mut c_void, id, &IID_NULL, LOCALE_USER_DEFAULT, flags, &mut params, res_ptr, &mut ex, &mut arg_err) };
        for v in &mut vargs {
            unsafe { VariantClear(v) };
        }
        if hr < 0 {
            return Err(if hr == DISP_E_EXCEPTION {
                let d = from_bstr(ex.bstr_description);
                let s = from_bstr(ex.bstr_source);
                unsafe {
                    SysFreeString(ex.bstr_description);
                    SysFreeString(ex.bstr_source);
                    SysFreeString(ex.bstr_help_file);
                }
                if d.is_empty() { format!("{s} {}", hr_text(ex.scode)) } else { d }
            } else if hr == DISP_E_MEMBERNOTFOUND {
                format!("unknown name: {name}")
            } else {
                format!("{name}: {}", hr_text(hr))
            });
        }
        let out = from_variant(&result);
        unsafe { VariantClear(&mut result) };
        Ok(out)
    }
}
