//! Encode unsigned integers for the CodeTracer value stream.
//!
//! VM registers and other 64-bit unsigned quantities are not `i64` values:
//! `u64::MAX` stored as `as i64` is `-1`. Values that fit in `i64` stay
//! `ValueRecord::Int`; larger ones are a non-negative `ValueRecord::BigInt`.

use codetracer_trace_types::{TypeId, ValueRecord};

/// Record `value` as an unsigned integer of type `type_id`.
pub fn unsigned_value(value: u64, type_id: TypeId) -> ValueRecord {
    match i64::try_from(value) {
        Ok(i) => ValueRecord::Int { i, type_id },
        Err(_) => ValueRecord::BigInt {
            b: value.to_be_bytes().to_vec(),
            negative: false,
            type_id,
        },
    }
}
