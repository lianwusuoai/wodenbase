//! Shared evaluation order and byte semantics for CONCAT and CONCAT_WS.
//! Octet consumers can process the same parts without constructing a string.

use super::{error, EvalScratch, ExprNode, FunctionKernel, QueryError, RowSource, Value, ValueRef};
use crate::engine::{expr, json};

/// Only bypass an unbounded JSON-to-CHAR conversion when the consumer
/// wants octets. Its binary and character results have identical bytes.
fn octets<'a>(
    node: &'a ExprNode,
    row: &'a dyn RowSource,
    scratch: &mut EvalScratch,
) -> Result<ValueRef<'a>, QueryError> {
    if let ExprNode::Function {
        kernel: FunctionKernel::JsonCharCast,
        args,
        collation_id: None,
        suppress_string_truncation: false,
        result_coercion: None,
    } = node
    {
        // This kernel binds a direct column. Never evaluate a non-leaf twice.
        if let Some(column @ ExprNode::Column(_)) = args.first() {
            let value = column.eval_ref(row, scratch)?;
            if matches!(value.as_value(), Value::Json(_) | Value::Null) {
                return Ok(value);
            }
        }
    }
    node.eval_ref(row, scratch)
}

pub(super) fn crc32(
    arg: &ExprNode,
    row: &dyn RowSource,
    scratch: &mut EvalScratch,
) -> Result<Value, QueryError> {
    if let ExprNode::Function {
        kernel: kernel @ (FunctionKernel::Concat | FunctionKernel::ConcatWs),
        args,
        collation_id: None,
        suppress_string_truncation: false,
        result_coercion: None,
    } = arg
    {
        return evaluate::<Checksum>(*kernel, args, row, scratch);
    }
    let value = octets(arg, row, scratch)?;
    if let Value::Json(bytes) = value.as_value() {
        let mut output = Checksum::default();
        output.json(bytes);
        return Ok(output.finish(false));
    }
    Ok(expr::crc32_value(value.as_value()))
}

pub(super) fn materialize(
    kernel: FunctionKernel,
    args: &[ExprNode],
    row: &dyn RowSource,
    scratch: &mut EvalScratch,
) -> Result<Value, QueryError> {
    evaluate::<Vec<u8>>(kernel, args, row, scratch)
}

trait Output: Default {
    const STREAM: bool;
    fn append(&mut self, function: &str, separator: &[u8], value: &Value) -> bool;
    fn finish(self, binary: bool) -> Value;
}

fn evaluate<T: Output>(
    kernel: FunctionKernel,
    args: &[ExprNode],
    row: &dyn RowSource,
    scratch: &mut EvalScratch,
) -> Result<Value, QueryError> {
    let ws = matches!(kernel, FunctionKernel::ConcatWs);
    let function = if ws { "concat_ws" } else { "concat" };
    if args.len() <= usize::from(ws) {
        return Err(error(
            crate::error::catalog::ER_WRONG_PARAMCOUNT_TO_NATIVE_FCT,
            format!(
                "Incorrect parameter count in the call to native function '{}'",
                function.to_ascii_uppercase()
            ),
        ));
    }
    let mut binary = false;
    let sep;
    let separator = if ws {
        sep = args[0].eval_ref(row, scratch)?;
        if sep.is_null() {
            return Ok(Value::Null);
        }
        binary = matches!(sep.as_value(), Value::Bytes(_) | Value::Geometry(_));
        expr::value_bytes_ref(sep.as_value())
    } else {
        std::borrow::Cow::Borrowed(&[][..])
    };
    let mut out = T::default();
    let mut first = true;
    for arg in &args[usize::from(ws)..] {
        let value = if T::STREAM {
            octets(arg, row, scratch)?
        } else {
            arg.eval_ref(row, scratch)?
        };
        if value.is_null() {
            if ws {
                continue;
            }
            return Ok(Value::Null);
        }
        let value = value.as_value();
        binary |= matches!(value, Value::Bytes(_) | Value::Geometry(_));
        if !out.append(function, if first { &[] } else { &separator }, value) {
            return Ok(Value::Null);
        }
        first = false;
    }
    Ok(out.finish(binary))
}

impl Output for Vec<u8> {
    const STREAM: bool = false;

    fn append(&mut self, function: &str, separator: &[u8], value: &Value) -> bool {
        let part = expr::value_bytes_ref(value);
        let size = self.len() as u64 + separator.len() as u64 + part.len() as u64;
        if expr::string_result_exceeds_packet(function, size) {
            return false;
        }
        self.extend_from_slice(separator);
        self.extend_from_slice(&part);
        true
    }

    fn finish(self, binary: bool) -> Value {
        if binary {
            Value::Bytes(self)
        } else {
            super::concat_utf8_value(self)
        }
    }
}

#[derive(Default)]
struct Checksum {
    hash: crc32fast::Hasher,
    size: u64,
    buffer: Vec<u8>,
}

impl Output for Checksum {
    const STREAM: bool = true;

    fn append(&mut self, function: &str, separator: &[u8], value: &Value) -> bool {
        if !separator.is_empty() {
            self.update(separator);
        }
        if let Value::Json(bytes) = value {
            self.json(bytes);
        } else {
            self.update(&expr::value_bytes_ref(value));
        }
        !expr::string_result_exceeds_packet(function, self.size)
    }

    fn finish(self, _: bool) -> Value {
        Value::UInt(self.hash.finalize() as u64)
    }
}

impl Checksum {
    fn update(&mut self, bytes: &[u8]) {
        self.hash.update(bytes);
        self.size += bytes.len() as u64;
    }

    fn flush(&mut self) {
        if !self.buffer.is_empty() {
            self.hash.update(&self.buffer);
            self.size += self.buffer.len() as u64;
            self.buffer.clear();
        }
    }

    fn json(&mut self, bytes: &[u8]) {
        // Match json::to_text_into for an invalid outer boundary.
        let Ok(doc) = json::JsonbRef::new(bytes) else {
            return;
        };
        let checkpoint = (self.hash.clone(), self.size);
        if let Err(err) = doc.write_compact(self) {
            // Corrupt input may be discovered after chunks have been sent.
            // Roll back just this argument, matching the String renderer.
            self.buffer.clear();
            (self.hash, self.size) = checkpoint;
            crate::engine::api::push_statement_condition(crate::error::ConditionLevel::Error, &err);
            self.update(b"null");
        } else {
            self.flush();
        }
    }
}

// Coalesce punctuation and small scalars. Large runs can go straight from
// a borrowed JSONB slice into the hash, even inside a single quoted value.
const CHUNK: usize = 8192;

impl json::TextOutput for Checksum {
    #[inline]
    fn push_str(&mut self, s: &str) {
        if self.buffer.len() + s.len() > CHUNK {
            self.flush();
            if s.len() >= CHUNK {
                self.update(s.as_bytes());
                return;
            }
        }
        self.buffer.extend_from_slice(s.as_bytes());
    }

    #[inline]
    fn push(&mut self, ch: char) {
        if self.buffer.len() + 4 > CHUNK {
            self.flush();
        }
        if ch.is_ascii() {
            self.buffer.push(ch as u8);
        } else {
            self.buffer
                .extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_rolls_back_partial_chunks_on_invalid_json() {
        let mut bytes = json::from_serde(&serde_json::json!(["x".repeat(CHUNK * 2), null]));
        *bytes.last_mut().unwrap() = 0xff;
        let mut out = Checksum::default();
        out.update(b"prefix,");
        out.json(&bytes);
        out.update(b",suffix");
        assert_eq!(out.size, b"prefix,null,suffix".len() as u64);
        assert_eq!(
            out.finish(false),
            Value::UInt(crc32fast::hash(b"prefix,null,suffix") as u64)
        );
        let mut text = String::from("prefix,");
        json::JsonbRef::new(&bytes).unwrap().write_text(&mut text);
        assert_eq!(text, "prefix,null");
    }
}
