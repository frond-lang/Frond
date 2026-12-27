//! Value formatting and layout queries for reflection and string conversion.

use super::{
    record_tagged_ptr, HeapObj, RecordRef, Registry, Scalar, ShapeKind, ThrowPayload, Value, F128,
    F16,
};
use rustc_hash::FxHashSet;
use std::sync::Arc;

fn format_scalar(sv: &Scalar) -> String {
    let tag = sv.tag();
    // The scalar tag selects the active union field.
    unsafe {
        match tag {
            super::ValueTag::Bool => (if sv.u8_val != 0 { "true" } else { "false" }).to_string(),
            super::ValueTag::Char => {
                let c = sv.char_val;
                // Code point → Unicode scalar value → char (covers all valid code points, including non-ASCII)
                char::from_u32(c)
                    .map(|ch| ch.to_string())
                    .unwrap_or_else(|| format!("U+{:04X}", c))
            }
            super::ValueTag::I8 => sv.i8_val.to_string(),
            super::ValueTag::I16 => sv.i16_val.to_string(),
            super::ValueTag::I32 => sv.i32_val.to_string(),
            super::ValueTag::I64 => sv.i64_val.to_string(),
            super::ValueTag::U8 => sv.u8_val.to_string(),
            super::ValueTag::U16 => sv.u16_val.to_string(),
            super::ValueTag::U32 => sv.u32_val.to_string(),
            super::ValueTag::U64 => sv.u64_val.to_string(),
            super::ValueTag::Isize => sv.isize_val.to_string(),
            super::ValueTag::Usize => sv.usize_val.to_string(),
            super::ValueTag::I128 => {
                i128::from_ne_bytes(std::mem::transmute(sv.i128_val)).to_string()
            }
            super::ValueTag::U128 => {
                u128::from_ne_bytes(std::mem::transmute(sv.u128_val)).to_string()
            }
            super::ValueTag::F16 => format!("{:?}", F16(sv.f16_val)),
            super::ValueTag::F32 => sv.f32_val.to_string(),
            super::ValueTag::F64 => sv.f64_val.to_string(),
            super::ValueTag::F128 => format!("{:?}", F128(std::mem::transmute(sv.f128_val))),
            _ => unreachable!("non-scalar tag in ScalarValue"),
        }
    }
}

pub fn format_record_value(r: &RecordRef) -> String {
    format_value(&Value::Record(r.clone()), 0)
}

// Each container schedules only its next field or element. The traversal
// stack grows with nesting depth, independently of the width of an array.
enum FormatStep {
    Visit(Value),
    Field(RecordRef, usize),
    Element(Arc<HeapObj>, usize),
    Leave(usize, &'static str),
}

/// Format a value without consuming the host stack. Only a reference to an
/// active ancestor denotes a cycle. Siblings may share a value freely.
pub fn format_value(v: &Value, _depth: u32) -> String {
    match v {
        Value::Str(s) => return s.to_string(),
        Value::Scalar(s) => return format_scalar(s),
        Value::Null => return "null".into(),
        Value::Void => return "void".into(),
        _ => {}
    }

    use FormatStep::*;
    let mut out = String::new();
    let mut active = FxHashSet::default();
    let mut work = vec![Visit(v.clone())];
    while let Some(step) = work.pop() {
        match step {
            Leave(id, suffix) => {
                active.remove(&id);
                out.push_str(suffix);
            }
            Field(record, i) => {
                if i != 0 {
                    out.push_str(", ");
                }
                if let Some(Some(name)) = record.shape().field_names.get(i) {
                    out.push_str(name);
                    out.push_str(": ");
                }
                let field = record.field(i);
                if i + 1 < record.field_count() {
                    work.push(Field(record, i + 1));
                }
                work.push(Visit(field));
            }
            Element(obj, i) => {
                let HeapObj::Array(array) = obj.as_ref() else {
                    unreachable!()
                };
                if i != 0 {
                    out.push_str(", ");
                }
                let element = array.get(i).unwrap_or(Value::VOID);
                if i + 1 < array.len() {
                    work.push(Element(obj, i + 1));
                }
                work.push(Visit(element));
            }
            Visit(Value::Str(s)) => out.push_str(&s),
            Visit(Value::Scalar(s)) => out.push_str(&format_scalar(&s)),
            Visit(Value::Null) => out.push_str("null"),
            Visit(Value::Void) => out.push_str("void"),
            Visit(Value::Record(record)) => {
                let id = record_tagged_ptr(&record) | Registry::RECORD_TAG;
                if !active.insert(id) {
                    out.push_str("...");
                    continue;
                }
                let shape = record.shape();
                if shape.kind == ShapeKind::Adt {
                    out.push_str(&shape.constructor);
                    if record.field_count() == 0 {
                        active.remove(&id);
                        continue;
                    }
                } else {
                    out.push_str(&crate::sema::Sema::display_type_name(&shape.type_name));
                }
                out.push('(');
                work.push(Leave(id, ")"));
                if shape.kind == ShapeKind::Newtype {
                    work.push(Visit(if record.field_count() == 0 {
                        Value::VOID
                    } else {
                        record.field(0)
                    }));
                } else if record.field_count() != 0 {
                    work.push(Field(record, 0));
                }
            }
            Visit(Value::Ref(obj)) => {
                let id = Arc::as_ptr(&obj) as usize;
                if !active.insert(id) {
                    out.push_str("...");
                    continue;
                }
                match obj.as_ref() {
                    HeapObj::Array(array) => {
                        out.push('[');
                        work.push(Leave(id, "]"));
                        if array.len() != 0 {
                            work.push(Element(obj, 0));
                        }
                    }
                    HeapObj::ThrowVal(t) => {
                        let (prefix, payload) = match &t.payload {
                            ThrowPayload::Ok(v) => ("Ok(", v),
                            ThrowPayload::Err(e) => ("Err(", e),
                        };
                        out.push_str(prefix);
                        work.push(Leave(id, ")"));
                        work.push(Visit(payload.clone()));
                    }
                    HeapObj::LazyVal(lazy) => {
                        work.push(Leave(id, ""));
                        if lazy.forced.load(std::sync::atomic::Ordering::Relaxed) {
                            // Release the cache lock before visiting the cached graph.
                            let cached = lazy.cached.lock().unwrap().clone();
                            if let Some(value) = cached {
                                work.push(Visit(value));
                            } else {
                                out.push_str("<lazy:empty>");
                            }
                        } else {
                            out.push_str("<lazy>");
                        }
                    }
                    HeapObj::ErrorVal(e) => {
                        out.push_str(&format!("{}({})", e.type_name, e.message));
                        active.remove(&id);
                    }
                    _ => {
                        out.push_str("<non-scalar>");
                        active.remove(&id);
                    }
                }
            }
        }
    }
    out
}

// =========================================================================
// Layout estimation — used by x.size() / x.alignment() reflect methods.
// =========================================================================

/// Public API: estimates layout size from a &Value (for compute_reflect_layout_size).
pub fn reflect_layout_size(v: &Value) -> u32 {
    value_size(v)
}

/// Public API: estimates alignment from a &Value (for compute_reflect_layout_align).
pub fn reflect_layout_alignment(v: &Value) -> u32 {
    value_alignment(v)
}

/// Estimates the byte size of a Value (used for Record/Adt/Newtype layout estimation).
fn value_size(v: &Value) -> u32 {
    match v {
        Value::Null | Value::Void => 0,
        Value::Scalar(sv) => match sv.tag() {
            super::ValueTag::Bool => 1,
            super::ValueTag::Char => 4,
            super::ValueTag::I8 | super::ValueTag::U8 => 1,
            super::ValueTag::I16 | super::ValueTag::U16 | super::ValueTag::F16 => 2,
            super::ValueTag::I32 | super::ValueTag::U32 | super::ValueTag::F32 => 4,
            super::ValueTag::I64
            | super::ValueTag::U64
            | super::ValueTag::F64
            | super::ValueTag::Isize
            | super::ValueTag::Usize => 8,
            super::ValueTag::I128 | super::ValueTag::U128 | super::ValueTag::F128 => 16,
            _ => unreachable!("non-scalar tag in ScalarValue"),
        },
        Value::Str(_) => 16,
        Value::Record(rec) => (0..rec.field_count())
            .map(|i| value_size(&rec.field(i)))
            .sum(),
        Value::Ref(r) => match &**r {
            HeapObj::Array(_) => 16,
            _ => 8,
        },
    }
}

/// Estimates the alignment of a Value.
fn value_alignment(v: &Value) -> u32 {
    match v {
        Value::Null | Value::Void => 1,
        Value::Scalar(sv) => match sv.tag() {
            super::ValueTag::Bool => 1,
            super::ValueTag::Char => 4,
            super::ValueTag::I8 | super::ValueTag::U8 => 1,
            super::ValueTag::I16 | super::ValueTag::U16 | super::ValueTag::F16 => 2,
            super::ValueTag::I32 | super::ValueTag::U32 | super::ValueTag::F32 => 4,
            super::ValueTag::I64
            | super::ValueTag::U64
            | super::ValueTag::F64
            | super::ValueTag::Isize
            | super::ValueTag::Usize => 8,
            super::ValueTag::I128 | super::ValueTag::U128 | super::ValueTag::F128 => 16,
            _ => unreachable!("non-scalar tag in ScalarValue"),
        },
        Value::Str(_) => 8,
        Value::Record(rec) => (0..rec.field_count())
            .map(|i| value_alignment(&rec.field(i)))
            .max()
            .unwrap_or(1),
        Value::Ref(r) => match &**r {
            HeapObj::Array(_) => 8,
            _ => 8,
        },
    }
}
