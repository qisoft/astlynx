//! Reject repeated JSON members before a later op, token or coordinate can
//! silently override the value the caller intended to approve.
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

pub fn parse(input: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Request>(input).map(|request| request.0)
}

struct Request(Value);

impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Strict)
    }
}

struct Strict;
impl<'de> Visitor<'de> for Strict {
    type Value = Request;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON with unique keys")
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Request, M::Error> {
        let mut object = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(M::Error::custom("duplicate JSON key"));
            }
            object.insert(key, map.next_value::<Request>()?.0);
        }
        Ok(Request(Value::Object(object)))
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Request, S::Error> {
        let mut array = vec![];
        while let Some(value) = seq.next_element::<Request>()? {
            array.push(value.0);
        }
        Ok(Request(Value::Array(array)))
    }
    fn visit_unit<E>(self) -> Result<Request, E> {
        Ok(Request(Value::Null))
    }
    fn visit_bool<E>(self, v: bool) -> Result<Request, E> {
        Ok(Request(v.into()))
    }
    fn visit_str<E>(self, v: &str) -> Result<Request, E> {
        Ok(Request(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Request, E> {
        Ok(Request(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Request, E> {
        Ok(Request(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Request, E> {
        Ok(Request(v.into()))
    }
}
