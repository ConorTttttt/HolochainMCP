//! Zome output as JSON, when nothing says what type it has.
//!
//! MessagePack has bytes and JSON does not. A hash becomes its usual `uhC...` text,
//! and any other bytes become `{ "base64": "..." }`.

use base64::prelude::{Engine, BASE64_STANDARD};
use holo_hash::{hash_type, HashType, HoloHash};
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Map, Number, Value};
use std::fmt;

/// Decodes any MessagePack value.
#[derive(Debug)]
pub(crate) struct Json(pub(crate) Value);

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(JsonVisitor).map(Self)
    }
}

struct JsonVisitor;

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a value with a JSON form")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        // JSON has no NaN or infinity. Text says which it was, and `null` would not.
        Ok(Number::from_f64(value).map_or_else(|| value.to_string().into(), Value::Number))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_bytes<E>(self, value: &[u8]) -> Result<Value, E> {
        Ok(match hash_text(value) {
            Some(hash) => hash.into(),
            None => json!({ "base64": BASE64_STANDARD.encode(value) }),
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(Json(item)) = items.next_element()? {
            out.push(item);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some((Json(key), Json(value))) = entries.next_entry()? {
            let key = match key {
                Value::String(text) => text,
                Value::Bool(_) | Value::Number(_) => key.to_string(),
                _ => return Err(A::Error::custom("a map key has no JSON form")),
            };
            if out.insert(key, value).is_some() {
                return Err(A::Error::custom("two map keys have the same JSON form"));
            }
        }
        Ok(Value::Object(out))
    }
}

fn hash_text(bytes: &[u8]) -> Option<String> {
    fn text<T: HashType>(bytes: &[u8]) -> Option<String> {
        let hash = HoloHash::<T>::try_from_raw_39(bytes.to_vec()).ok()?;
        Some(hash.to_string())
    }
    // Text made from a hash carries a checksum of these four bytes, so a wrong one
    // must not be passed off as a hash.
    let core = bytes.get(3..35)?;
    if bytes.len() != 39 || holo_hash::encode::holo_dht_location_bytes(core) != bytes[35..] {
        return None;
    }
    text::<hash_type::Action>(bytes)
        .or_else(|| text::<hash_type::Entry>(bytes))
        .or_else(|| text::<hash_type::Agent>(bytes))
        .or_else(|| text::<hash_type::Dna>(bytes))
        .or_else(|| text::<hash_type::External>(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use holo_hash::{ActionHash, AgentPubKey, DnaHash};
    use holochain_client::ExternIO;
    use serde::Serialize;
    use std::collections::BTreeMap;

    fn json_of(value: impl Serialize + fmt::Debug) -> Value {
        ExternIO::encode(value).unwrap().decode::<Json>().unwrap().0
    }

    #[test]
    fn hashes_become_their_usual_text() {
        let action = ActionHash::from_raw_32(vec![7; 32]);
        let agent = AgentPubKey::from_raw_32(vec![8; 32]);
        let dna = DnaHash::from_raw_32(vec![9; 32]);
        assert_eq!(
            json_of((&action, &agent, &dna)),
            json!([action.to_string(), agent.to_string(), dna.to_string()])
        );
        assert_eq!(
            json_of(BTreeMap::from([(&action, 1)])),
            json!({ action.to_string(): 1 })
        );
    }

    #[test]
    fn other_bytes_are_labelled_and_a_damaged_hash_is_not_a_hash() {
        let io = |bytes: &[u8]| json_of(ExternIO(bytes.to_vec()));
        assert_eq!(io(&[1, 2, 3]), json!({ "base64": "AQID" }));
        let mut raw = ActionHash::from_raw_32(vec![7; 32]).get_raw_39().to_vec();
        raw[38] ^= 1;
        assert!(io(&raw)["base64"].is_string());
    }

    #[test]
    fn numbers_and_nothing_survive() {
        assert_eq!(json_of(u64::MAX), json!(u64::MAX));
        assert_eq!(json_of(i64::MIN), json!(i64::MIN));
        assert_eq!(json_of(f64::NAN), json!("NaN"));
        assert_eq!(json_of(()), Value::Null);
        assert_eq!(json_of(BTreeMap::from([(1, true)])), json!({ "1": true }));
    }
}
