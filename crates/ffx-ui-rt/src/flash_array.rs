//! `Array` members beyond `push`/`pop`/`join`/`indexOf` (`escmenu`), and the
//! global `isNaN`/`parseInt`. ECMA-262 semantics, as Flash Player's `Array`.

use super::{AsResult, Kind, Rt, Value, arg};

/// Index argument resolved as `slice`/`splice` do: negative counts from the
/// end, clamped to `0..=len`.
fn rel(n: f64, len: usize) -> usize {
    let n = if n.is_nan() { 0.0 } else { n.trunc() };
    if n < 0.0 {
        (len as f64 + n).max(0.0) as usize
    } else {
        n.min(len as f64) as usize
    }
}

impl Rt {
    /// `concat`, `slice`, `splice`, `lastIndexOf`, `shift`, `unshift`,
    /// `reverse`; `None` for any other name.
    pub(super) fn array_extra(&mut self, name: &str, o: u32, args: &[Value]) -> Option<AsResult<Value>> {
        if !matches!(
            name,
            "concat" | "slice" | "splice" | "lastIndexOf" | "shift" | "unshift" | "reverse"
        ) {
            return None;
        }
        let Kind::Array(items) = &self.objs[o as usize].kind else {
            return None;
        };
        let items = items.clone();
        let len = items.len();
        Some((|| {
            Ok(match name {
                "concat" => {
                    let mut out = items;
                    for a in args {
                        match a {
                            Value::Object(r) if matches!(self.objs[r.0 as usize].kind, Kind::Array(_)) => {
                                if let Kind::Array(v) = &self.objs[r.0 as usize].kind {
                                    out.extend(v.iter().cloned());
                                }
                            }
                            other => out.push(other.clone()),
                        }
                    }
                    self.new_array(out)
                }
                "slice" => {
                    let a = rel(self.to_number(&arg(args, 0))?, len);
                    let b = if matches!(arg(args, 1), Value::Undefined) {
                        len
                    } else {
                        rel(self.to_number(&arg(args, 1))?, len)
                    };
                    self.new_array(items[a..b.max(a)].to_vec())
                }
                "splice" => {
                    let start = rel(self.to_number(&arg(args, 0))?, len);
                    let del = if args.len() < 2 {
                        len - start
                    } else {
                        (self.to_number(&args[1])?.max(0.0) as usize).min(len - start)
                    };
                    let mut v = items;
                    let removed: Vec<Value> = v
                        .splice(start..start + del, args.iter().skip(2).cloned())
                        .collect();
                    self.objs[o as usize].kind = Kind::Array(v);
                    self.new_array(removed)
                }
                "lastIndexOf" => {
                    let want = arg(args, 0);
                    let mut at = -1;
                    for (i, x) in items.iter().enumerate() {
                        if self.strict_equals(x, &want) {
                            at = i32::try_from(i).unwrap_or(-1);
                        }
                    }
                    Value::Int(at)
                }
                "shift" => {
                    let mut v = items;
                    let first = if v.is_empty() { Value::Undefined } else { v.remove(0) };
                    self.objs[o as usize].kind = Kind::Array(v);
                    first
                }
                "unshift" => {
                    let mut v = args.to_vec();
                    v.extend(items);
                    let n = i32::try_from(v.len()).unwrap_or(i32::MAX);
                    self.objs[o as usize].kind = Kind::Array(v);
                    Value::Int(n)
                }
                _ => {
                    let mut v = items;
                    v.reverse();
                    self.objs[o as usize].kind = Kind::Array(v);
                    Value::Object(super::ObjRef(o))
                }
            })
        })())
    }

    /// The global `isNaN` and `parseInt` (radix 10 or 16 prefix).
    pub(super) fn global_extra(&mut self, name: &str, args: &[Value]) -> Option<AsResult<Value>> {
        let a0 = arg(args, 0);
        Some(match name {
            "isNaN" => self.to_number(&a0).map(|n| Value::Bool(n.is_nan())),
            "parseInt" => (|| {
                let s = String::from_utf16_lossy(&self.to_string(&a0));
                let s = s.trim_start();
                let (neg, s) = match s.strip_prefix('-') {
                    Some(r) => (true, r),
                    None => (false, s.strip_prefix('+').unwrap_or(s)),
                };
                let radix = match arg(args, 1) {
                    Value::Undefined => 0,
                    r => self.to_int32(&r)?,
                };
                let (radix, s) = match (radix, s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))) {
                    (0 | 16, Some(r)) => (16, r),
                    (0, None) => (10, s),
                    (r, _) => (u32::try_from(r).unwrap_or(10), s),
                };
                let digits: String = s.chars().take_while(|c| c.is_digit(radix)).collect();
                Ok(match i64::from_str_radix(&digits, radix) {
                    Ok(v) => Value::Number(if neg { -(v as f64) } else { v as f64 }),
                    Err(_) => Value::Number(f64::NAN),
                })
            })(),
            _ => return None,
        })
    }
}
