//! CBOR encodes None and Some(null) alike. Preserve the outer tag in binary state only.
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub(crate) fn serialize<T: Serialize, S: Serializer>(
    value: &Option<T>,
    s: S,
) -> Result<S::Ok, S::Error> {
    if s.is_human_readable() {
        value.serialize(s)
    } else {
        value.as_ref().map(|inner| (inner,)).serialize(s)
    }
}

pub(crate) fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    if d.is_human_readable() {
        Option::deserialize(d)
    } else {
        Ok(Option::<(T,)>::deserialize(d)?.map(|(value,)| value))
    }
}

pub(crate) mod targets {
    use rustc_hash::FxHashMap;
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_json::Value;

    pub(crate) fn serialize<S: Serializer>(
        targets: &FxHashMap<String, Option<Value>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_map(
            targets
                .iter()
                .map(|(owner, value)| (owner, value.as_ref().map(|v| (v,)))),
        )
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<FxHashMap<String, Option<Value>>, D::Error> {
        Ok(FxHashMap::<String, Option<(Value,)>>::deserialize(d)?
            .into_iter()
            .map(|(owner, value)| (owner, value.map(|(v,)| v)))
            .collect())
    }
}
