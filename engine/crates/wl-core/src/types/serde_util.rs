//! Serde helpers shared by the types.

/// A map keyed by input number, written with string keys as JSON requires (`{"1": ...}`). Works inside tagged enums
/// too, where serde buffers keys as strings.
pub(crate) mod int_key_map {
    use serde::de::Error as _;
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<V: Serialize, S: Serializer>(map: &BTreeMap<u32, V>, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            m.serialize_entry(&k.to_string(), v)?;
        }
        m.end()
    }

    pub fn deserialize<'de, V: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<u32, V>, D::Error> {
        BTreeMap::<String, V>::deserialize(d)?
            .into_iter()
            .map(|(k, v)| match k.parse::<u32>() {
                Ok(n) => Ok((n, v)),
                Err(_) => Err(D::Error::custom(format!("map key {k:?} is not an input number"))),
            })
            .collect()
    }
}

/// A map keyed by source, written in the order of the keys' wire strings (what `serde_json::Value` objects sort by).
pub(crate) fn sends_by_name<V: serde::Serialize, S: serde::Serializer>(
    map: &std::collections::BTreeMap<super::source::Source, V>,
    s: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let sorted: std::collections::BTreeMap<String, &V> = map.iter().map(|(k, v)| (k.to_string(), v)).collect();
    let mut m = s.serialize_map(Some(sorted.len()))?;
    for (k, v) in sorted {
        m.serialize_entry(&k, v)?;
    }
    m.end()
}

/// `false`, left out of the document it is written in (`Stem.mute`).
pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}

/// A level where `null` is silence (CORE-API 3), read as minus infinity, which JSON writes as `null` again
/// (`Stem.default_db`).
pub(crate) fn db_or_silence<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f32, D::Error> {
    <Option<f32> as serde::Deserialize>::deserialize(d).map(|db| db.unwrap_or(f32::NEG_INFINITY))
}

/// `0`, left out of the document it is written in (`ArrangementBlock.early_beats`).
pub(crate) fn is_zero_u8(n: &u8) -> bool {
    *n == 0
}

/// `Option<Option<T>>`: field absent = `None` (unchanged), `null` = `Some(None)`, a value = `Some(Some(v))`.
/// Use with `#[serde(default, with = "double_option", skip_serializing_if = "Option::is_none")]`.
pub(crate) mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(v: &Option<Option<T>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            None => s.serialize_none(),
            Some(inner) => inner.serialize(s),
        }
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(d).map(Some)
    }
}
