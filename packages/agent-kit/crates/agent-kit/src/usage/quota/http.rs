use super::{Error, Kind, Window, valid};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::{collections::BTreeSet, fmt, marker::PhantomData};

/// A source-local account. A provider binding is an untrusted display hint.
pub struct Account {
    pub id: String,
    pub label: String,
    pub provider_instance_id: Option<String>,
    pub windows: Vec<Window>,
}

// Serde also accepts positional arrays for structs. The wire format
// requires named fields at each level, including nested windows.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Map<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Map<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a quota object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        d.deserialize_map(Map(PhantomData))
    }
}

#[derive(Deserialize)]
struct Response {
    version: u64,
    accounts: Vec<Object<Row>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: String,
    label: String,
    #[serde(default, deserialize_with = "present")]
    provider_instance_id: Option<String>,
    windows: Vec<Object<Slot>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Slot {
    id: String,
    label: String,
    kind: Kind,
    used_percent: f64,
    #[serde(default, deserialize_with = "present")]
    resets_at: Option<String>,
}

// Optional fields may be omitted. An explicit null is not a string.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

/// Decode a version 1 quota response body after an authorized GET.
/// Supply an ISO date parser returning Unix milliseconds. No response
/// content is included in errors. Unknown extension fields are ignored.
///
/// # Errors
/// Rejects oversized or malformed bodies, unsupported versions, invalid
/// identifiers, conflicting slots, invalid percentages and reset times.
pub fn decode_http(
    body: &[u8],
    max_bytes: usize,
    mut parse_time: impl FnMut(&str) -> Option<i64>,
) -> Result<Vec<Account>, Error> {
    if body.len() > max_bytes {
        return Err(Error::Size);
    }
    let Object(response): Object<Response> =
        serde_json::from_slice(body).map_err(|_| Error::Format)?;
    if response.version != 1 {
        return Err(Error::Version);
    }
    let mut accounts = Vec::with_capacity(response.accounts.len());
    let mut ids = BTreeSet::new();
    for Object(row) in response.accounts {
        if !valid(&row.id)
            || !valid(&row.label)
            || row
                .provider_instance_id
                .as_deref()
                .is_some_and(|id| !valid(id))
        {
            return Err(Error::Invalid);
        }
        if !ids.insert(row.id.clone()) {
            return Err(Error::Duplicate);
        }
        let mut windows = Vec::with_capacity(row.windows.len());
        let mut slots = BTreeSet::new();
        for Object(slot) in row.windows {
            let mut window = Window::new(&slot.id, slot.kind, slot.used_percent);
            window.label = slot.label;
            window.validate()?;
            if !slots.insert(slot.id) {
                return Err(Error::Duplicate);
            }
            if let Some(time) = slot.resets_at {
                window.resets_at = Some(parse_time(&time).ok_or(Error::Reset)?);
            }
            windows.push(window);
        }
        accounts.push(Account {
            id: row.id,
            label: row.label,
            provider_instance_id: row.provider_instance_id,
            windows,
        });
    }
    Ok(accounts)
}
