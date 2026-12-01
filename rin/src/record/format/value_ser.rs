//! `[value.display]` 形式の有界反復値シリアライザ（共有 DAG 展開爆発防止）。

use std::fmt::{self, Write as _};

use crate::value::Value;
use crate::value_ref::{ValueRef, ValueTag};

use super::RinStrDisplay;
use crate::record::hook::RecordValueRef;
use crate::record::types::RecordedField;

struct BoundedWriter {
    buf: String,
    max_bytes: usize,
    exceeded: bool,
}

impl BoundedWriter {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: String::new(),
            max_bytes,
            exceeded: false,
        }
    }

    fn push_str(&mut self, s: &str) -> Result<(), &'static str> {
        if self.buf.len().saturating_add(s.len()) > self.max_bytes {
            self.exceeded = true;
            return Err("max_record_bytes");
        }
        self.buf.push_str(s);
        Ok(())
    }
}

impl fmt::Write for BoundedWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.buf.len().saturating_add(s.len()) > self.max_bytes {
            self.exceeded = true;
            return Err(fmt::Error);
        }
        self.buf.push_str(s);
        Ok(())
    }
}

struct RinFloatDisplay(f64);
impl fmt::Display for RinFloatDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::lexer::write_rin_float(f, self.0)
    }
}

struct RinCharDisplay(char);
impl fmt::Display for RinCharDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::lexer::write_rin_char(f, self.0)
    }
}

/// `RecordValueRef` を `max_nodes` と `max_bytes` の上限内で `[value.display]` 形式の文字列へ直列化する。
///
/// 共有 DAG 構造でも上限ノード数・上限バイト数を超えた時点で即座に中断し、
/// `RecordedField::Omitted(reason)` を返す（完全複製を行わない）。
pub(crate) fn serialize_record_value(
    val: RecordValueRef<'_>,
    max_nodes: usize,
    max_bytes: usize,
) -> RecordedField<String> {
    match serialize_record_value_inner(val, max_nodes, max_bytes) {
        Ok(s) => RecordedField::Present(s),
        Err(reason) => RecordedField::Omitted(reason.to_owned()),
    }
}

enum SerFrame<'a> {
    Pool(ValueRef<'a>),
    Owned(&'a Value),
    Text(&'static str),
    Key(&'a str),
}

fn serialize_record_value_inner(
    root: RecordValueRef<'_>,
    max_nodes: usize,
    max_bytes: usize,
) -> Result<String, &'static str> {
    let mut w = BoundedWriter::new(max_bytes);
    let mut nodes = 0usize;
    let mut stack: Vec<SerFrame<'_>> = Vec::with_capacity(16);
    match root {
        RecordValueRef::Pool(vr) => stack.push(SerFrame::Pool(vr)),
        RecordValueRef::Owned(v) => stack.push(SerFrame::Owned(v)),
    }

    while let Some(frame) = stack.pop() {
        match frame {
            SerFrame::Text(s) => w.push_str(s)?,
            SerFrame::Key(k) => {
                w.push_str(k)?;
                w.push_str(": ")?;
            }
            SerFrame::Pool(vr) => {
                nodes += 1;
                if nodes > max_nodes {
                    return Err("max_value_nodes");
                }
                match vr.tag() {
                    ValueTag::Void => w.push_str("void")?,
                    ValueTag::Int => {
                        write!(w, "{}", vr.as_int().unwrap()).map_err(|_| "max_record_bytes")?;
                    }
                    ValueTag::Float => {
                        write!(w, "{}", RinFloatDisplay(vr.as_float().unwrap()))
                            .map_err(|_| "max_record_bytes")?;
                    }
                    ValueTag::Bool => {
                        w.push_str(if vr.as_bool().unwrap() {
                            "true"
                        } else {
                            "false"
                        })?;
                    }
                    ValueTag::Char => {
                        write!(w, "{}", RinCharDisplay(vr.as_char().unwrap()))
                            .map_err(|_| "max_record_bytes")?;
                    }
                    ValueTag::Text => {
                        write!(w, "{}", RinStrDisplay(vr.as_text().unwrap()))
                            .map_err(|_| "max_record_bytes")?;
                    }
                    ValueTag::Ident => {
                        w.push_str("'")?;
                        w.push_str(vr.as_ident().unwrap())?;
                    }
                    ValueTag::None => w.push_str("none")?,
                    ValueTag::Some => {
                        w.push_str("some(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Pool(vr.as_some().unwrap()));
                    }
                    ValueTag::Ok => {
                        w.push_str("ok(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Pool(vr.as_ok().unwrap()));
                    }
                    ValueTag::Err => {
                        w.push_str("err(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Pool(vr.as_err().unwrap()));
                    }
                    ValueTag::List => {
                        let len = vr.list_len().unwrap();
                        if len == 0 {
                            w.push_str("[]")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            let items: Vec<ValueRef<'_>> = vr.as_list().unwrap().collect();
                            w.push_str("[")?;
                            stack.push(SerFrame::Text("]"));
                            for (i, item) in items.into_iter().enumerate().rev() {
                                stack.push(SerFrame::Pool(item));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    ValueTag::Array => {
                        let arr = vr.as_array().unwrap();
                        let len = arr.len();
                        if len == 0 {
                            w.push_str("#[]")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str("#[")?;
                            stack.push(SerFrame::Text("]"));
                            for i in (0..len).rev() {
                                stack.push(SerFrame::Pool(arr.get(i).unwrap()));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    ValueTag::Tuple => {
                        let tup = vr.as_tuple().unwrap();
                        let len = tup.len();
                        if len == 0 {
                            w.push_str("(tuple)")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str("(tuple ")?;
                            stack.push(SerFrame::Text(")"));
                            for i in (0..len).rev() {
                                stack.push(SerFrame::Pool(tup.get(i).unwrap()));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    ValueTag::Struct => {
                        let st = vr.as_struct().unwrap();
                        w.push_str(st.name())?;
                        let len = st.len();
                        if len == 0 {
                            w.push_str(" {}")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str(" { ")?;
                            stack.push(SerFrame::Text(" }"));
                            for i in (0..len).rev() {
                                let (k, v) = st.get(i).unwrap();
                                stack.push(SerFrame::Pool(v));
                                stack.push(SerFrame::Key(k));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    ValueTag::Variant => {
                        let var = vr.as_variant().unwrap();
                        w.push_str(var.type_name())?;
                        w.push_str(".")?;
                        w.push_str(var.variant())?;
                        if let Some(d) = var.data() {
                            w.push_str("(")?;
                            stack.push(SerFrame::Text(")"));
                            stack.push(SerFrame::Pool(d));
                        }
                    }
                    ValueTag::Fn => return Err("non_serializable"),
                }
            }
            SerFrame::Owned(v) => {
                nodes += 1;
                if nodes > max_nodes {
                    return Err("max_value_nodes");
                }
                match v {
                    Value::Void => w.push_str("void")?,
                    Value::Int(n) => {
                        write!(w, "{n}").map_err(|_| "max_record_bytes")?;
                    }
                    Value::Float(x) => {
                        write!(w, "{}", RinFloatDisplay(*x)).map_err(|_| "max_record_bytes")?;
                    }
                    Value::Bool(b) => {
                        w.push_str(if *b { "true" } else { "false" })?;
                    }
                    Value::Char(c) => {
                        write!(w, "{}", RinCharDisplay(*c)).map_err(|_| "max_record_bytes")?;
                    }
                    Value::Text(s) => {
                        write!(w, "{}", RinStrDisplay(s.as_str()))
                            .map_err(|_| "max_record_bytes")?;
                    }
                    Value::Ident(s) => {
                        w.push_str("'")?;
                        w.push_str(s.as_str())?;
                    }
                    Value::None => w.push_str("none")?,
                    Value::Some(inner) => {
                        w.push_str("some(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Owned(inner));
                    }
                    Value::Ok(inner) => {
                        w.push_str("ok(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Owned(inner));
                    }
                    Value::Err(inner) => {
                        w.push_str("err(")?;
                        stack.push(SerFrame::Text(")"));
                        stack.push(SerFrame::Owned(inner));
                    }
                    Value::List(xs) => {
                        let len = xs.len();
                        if len == 0 {
                            w.push_str("[]")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            let items: Vec<&Value> = xs.iter().collect();
                            w.push_str("[")?;
                            stack.push(SerFrame::Text("]"));
                            for (i, item) in items.into_iter().enumerate().rev() {
                                stack.push(SerFrame::Owned(item));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    Value::Array(xs) => {
                        let len = xs.len();
                        if len == 0 {
                            w.push_str("#[]")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str("#[")?;
                            stack.push(SerFrame::Text("]"));
                            for (i, item) in xs.iter().enumerate().rev() {
                                stack.push(SerFrame::Owned(item));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    Value::Tuple(xs) => {
                        let len = xs.len();
                        if len == 0 {
                            w.push_str("(tuple)")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str("(tuple ")?;
                            stack.push(SerFrame::Text(")"));
                            for (i, item) in xs.iter().enumerate().rev() {
                                stack.push(SerFrame::Owned(item));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    Value::Struct { name, fields } => {
                        w.push_str(name.as_str())?;
                        let len = fields.len();
                        if len == 0 {
                            w.push_str(" {}")?;
                        } else {
                            if nodes.saturating_add(len) > max_nodes {
                                return Err("max_value_nodes");
                            }
                            w.push_str(" { ")?;
                            stack.push(SerFrame::Text(" }"));
                            let entries: Vec<(&str, &Value)> =
                                fields.iter().map(|(k, v)| (k.as_str(), v)).collect();
                            for (i, (k, val)) in entries.into_iter().enumerate().rev() {
                                stack.push(SerFrame::Owned(val));
                                stack.push(SerFrame::Key(k));
                                if i > 0 {
                                    stack.push(SerFrame::Text(" "));
                                }
                            }
                        }
                    }
                    Value::Variant {
                        type_name,
                        variant,
                        data,
                    } => {
                        w.push_str(type_name.as_str())?;
                        w.push_str(".")?;
                        w.push_str(variant.as_str())?;
                        if let Some(d) = data {
                            w.push_str("(")?;
                            stack.push(SerFrame::Text(")"));
                            stack.push(SerFrame::Owned(d));
                        }
                    }
                    Value::Builtin(_) => return Err("non_serializable"),
                }
            }
        }
    }

    Ok(w.buf)
}
