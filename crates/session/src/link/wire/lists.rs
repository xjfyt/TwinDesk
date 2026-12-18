//! Preflight extended JSON messages before allocating an untyped tree.
//! Small messages remain subject to the same limits in the feature workers.
use serde::{
    Deserialize, Deserializer,
    de::{self, SeqAccess, Visitor},
};
use std::{borrow::Cow, fmt};

pub(super) fn valid(kind: &str, text: &str) -> bool {
    match kind {
        "clip.queue" => serde_json::from_str::<Clips>(text).is_ok(),
        "fs.list" => serde_json::from_str::<Directory>(text).is_ok_and(|list| {
            list.path.encode_utf16().count() <= 1000 && list.error.is_none_or(|e| e.len() <= 4096)
        }),
        _ => false,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clips {
    #[serde(rename = "t")]
    _kind: String,
    #[serde(rename = "items", deserialize_with = "clips")]
    _items: (),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Directory<'a> {
    #[serde(rename = "t")]
    _kind: String,
    #[serde(borrow)]
    path: Cow<'a, str>,
    #[serde(rename = "items", deserialize_with = "files")]
    _items: (),
    #[serde(rename = "free")]
    _free: Option<u64>,
    #[serde(rename = "total")]
    _total: Option<u64>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyItem<'a> {
    #[serde(borrow)]
    text: Cow<'a, str>,
    #[serde(rename = "at")]
    _at: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileItem<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(rename = "dir")]
    _dir: bool,
    #[serde(rename = "at")]
    _at: Option<i64>,
    #[serde(rename = "size")]
    _size: Option<u64>,
    #[serde(rename = "n")]
    _n: Option<u64>,
}

fn clips<'de, D: Deserializer<'de>>(de: D) -> Result<(), D::Error> {
    de.deserialize_seq(Items::Clips)
}

fn files<'de, D: Deserializer<'de>>(de: D) -> Result<(), D::Error> {
    de.deserialize_seq(Items::Files)
}

enum Items {
    Clips,
    Files,
}

impl<'de> Visitor<'de> for Items {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a bounded list")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        // Deserialize one row at a time; unknown nested metadata cannot
        // multiply the memory cost of a short item.
        let mut count = 0;
        match self {
            Self::Clips => {
                let mut bytes = 0;
                while let Some(item) = seq.next_element::<CopyItem>()? {
                    count += 1;
                    bytes += item.text.len();
                    if count > 50 || item.text.len() > 256 * 1024 || bytes > 1024 * 1024 {
                        return Err(de::Error::custom("clipboard queue too large"));
                    }
                }
            }
            Self::Files => {
                while let Some(item) = seq.next_element::<FileItem>()? {
                    count += 1;
                    if count > 5000 || item.name.encode_utf16().count() > 255 {
                        return Err(de::Error::custom("directory listing too large"));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::route_large;
    use serde_json::json;

    #[test]
    fn large_clip_queue_bounds_are_on_decoded_bytes_and_item_count() {
        let item = json!({"text":"\n".repeat(256 * 1024),"at":77});
        let mut list = json!({"t":"clip.queue","items":vec![item;4]});
        assert!(route_large(&list.to_string()).unwrap());
        list["items"]
            .as_array_mut()
            .unwrap()
            .push(json!({"text":"x"}));
        assert!(!route_large(&list.to_string()).unwrap());
        list["items"] = json!(vec![json!({"text":"x"}); 51]);
        assert!(!route_large(&list.to_string()).unwrap());
    }

    #[test]
    fn large_phone_directory_accepts_flat_rows_only() {
        let item = json!({"name":"IMG_001.jpg","dir":false,"size":444,"at":12});
        let mut list = json!({"t":"fs.list","path":"DCIM","items":vec![item;5000]});
        assert!(route_large(&list.to_string()).unwrap());
        list["items"][0]["extra"] = json!([[[true]]]);
        assert!(!route_large(&list.to_string()).unwrap());
    }
}
