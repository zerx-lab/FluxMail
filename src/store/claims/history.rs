//! A small ordered index points at individually replaceable batches.
//! One old JSON array can still be read, including a packed array left
//! by an interrupted migration.
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    rc::Rc,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use nsh_core::storage::{QUOTA, Storage};
use serde::{Deserialize, Serialize};

use super::{Batch, Book, FAILURE, Message};

const ROOT: &str = "fluxmail.expense_history.v1";
const PREFIX: &str = "fluxmail.expense_history.v2.";
const FULL: Message = Message::Label("finance.history.full");
const SMALL: usize = 4096;
// Leave 1 MiB of the device quota for other preferences. Bound expansion
// separately so a packed register cannot allocate without limit.
const STORED: usize = 4 * 1024 * 1024;
const DECODED: usize = 8 * 1024 * 1024;
// Keep space for payments and delivery updates when admitting a new batch.
const EDIT_SPACE: usize = 256 * 1024;

#[derive(Deserialize, Serialize)]
struct Index {
    parts: Vec<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Part {
    key: String,
    stored: usize,
    decoded: usize,
}

fn put(key: &str, text: String) -> Result<(), Message> {
    Storage::set_item(key, text).map_err(|e| if e.bytes > QUOTA { FULL } else { FAILURE })
}

fn pack(text: String) -> Result<String, Message> {
    if text.len() < SMALL {
        return Ok(text);
    }
    let mut stream = ZlibEncoder::new(Vec::new(), Compression::fast());
    stream.write_all(text.as_bytes()).map_err(|_| FAILURE)?;
    let compressed = stream.finish().map_err(|_| FAILURE)?;
    let packed = format!("z:{}", STANDARD.encode(compressed));
    Ok(if packed.len() < text.len() {
        packed
    } else {
        text
    })
}

fn unpack(value: String, remaining: usize) -> Option<String> {
    let Some(data) = value.strip_prefix("z:") else {
        return (value.len() <= remaining).then_some(value);
    };
    let bytes = STANDARD.decode(data).ok()?;
    let mut text = String::new();
    ZlibDecoder::new(bytes.as_slice())
        .take(u64::try_from(remaining).ok()? + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= remaining).then_some(text)
}

impl Book {
    pub(super) fn load() -> Option<Self> {
        let Some(root) = Storage::get_item(ROOT) else {
            // A missing index must not turn orphaned history into a new
            // empty register that can silently overwrite the old data.
            return Storage::get_all_keys()
                .iter()
                .all(|key| !key.starts_with(PREFIX))
                .then(Self::default);
        };
        let root = unpack(root, DECODED)?;
        let mut files = HashMap::new();
        let batches = if root.trim_start().starts_with('[') {
            let legacy: Vec<Batch> = serde_json::from_str(&root).ok()?;
            legacy.into_iter().map(Rc::new).collect()
        } else {
            let index: Index = serde_json::from_str(&root).ok()?;
            let mut batches = Vec::with_capacity(index.parts.len());
            let mut left = DECODED;
            for key in index.parts {
                if !key.starts_with(PREFIX) {
                    return None;
                }
                let stored = Storage::get_item(&key)?;
                let size = key.len() + stored.len();
                let json = unpack(stored, left)?;
                left -= json.len();
                let batch: Batch = serde_json::from_str(&json).ok()?;
                let part = Part {
                    key,
                    stored: size,
                    decoded: json.len(),
                };
                if files.insert(batch.id.clone(), part).is_some() {
                    return None;
                }
                batches.push(Rc::new(batch));
            }
            batches
        };
        let active: HashSet<_> = files.values().map(|part| &part.key).collect();
        // A crash can leave staged or superseded parts. Only a complete
        // index authorizes removing them.
        for key in Storage::get_all_keys() {
            if key.starts_with(PREFIX) && !active.contains(&key) {
                Storage::remove_item(&key);
            }
        }
        Some(Self {
            batches,
            files: Rc::new(files),
        })
    }

    pub(super) fn persist(&self, old: &Self) -> Result<HashMap<String, Part>, Message> {
        match self.persist_parts(old) {
            // The old array may fit but staging all its parts alongside
            // it may not. Allow editing or reducing it in place.
            Err(FULL) if old.files.is_empty() && self.batches.len() <= old.batches.len() => {
                let batches: Vec<_> = self.batches.iter().map(Rc::as_ref).collect();
                let json = serde_json::to_string(&batches).map_err(|_| FAILURE)?;
                if json.len() > DECODED {
                    return Err(FULL);
                }
                let packed = pack(json)?;
                if ROOT.len() + packed.len() > STORED {
                    return Err(FULL);
                }
                put(ROOT, packed)?;
                Ok(HashMap::new())
            }
            result => result,
        }
    }

    fn persist_parts(&self, old: &Self) -> Result<HashMap<String, Part>, Message> {
        let previous: HashMap<_, _> = old.batches.iter().map(|b| (b.id.as_str(), b)).collect();
        let mut files = HashMap::new();
        let mut pending = Vec::new();
        let mut index = Index { parts: Vec::new() };
        let reserve = if self.batches.len() > old.batches.len() {
            EDIT_SPACE
        } else {
            0
        };
        let mut stored = ROOT.len() + reserve;
        let mut decoded = reserve;
        for batch in &self.batches {
            let part = if let Some(part) = old.files.get(&batch.id)
                && previous
                    .get(batch.id.as_str())
                    .is_some_and(|prior| Rc::ptr_eq(batch, prior))
            {
                part.clone()
            } else {
                let json = serde_json::to_string(batch.as_ref()).map_err(|_| FAILURE)?;
                if old.files.is_empty() && self.batches.len() == 1 && json.len() < SMALL {
                    put(ROOT, format!("[{json}]"))?;
                    return Ok(files);
                }
                let raw = json.len();
                if raw > DECODED - decoded {
                    return Err(FULL);
                }
                let text = pack(json)?;
                let key = format!("{PREFIX}{}", uuid::Uuid::new_v4().simple());
                let size = key.len() + text.len();
                pending.push((batch.id.as_str(), text));
                Part {
                    key,
                    stored: size,
                    decoded: raw,
                }
            };
            decoded += part.decoded;
            stored += part.stored;
            if decoded > DECODED || stored > STORED {
                return Err(FULL);
            }
            index.parts.push(part.key.clone());
            if files.insert(batch.id.clone(), part).is_some() {
                return Err(FAILURE);
            }
        }
        let root = serde_json::to_string(&index).map_err(|_| FAILURE)?;
        if stored + root.len() > STORED {
            return Err(FULL);
        }
        // A single edit can replace its value atomically, even when a
        // second copy would exceed the shared quota.
        if let [(id, _)] = pending.as_slice()
            && let Some(prior) = old.files.get(*id)
            && self.batches.len() == old.batches.len()
        {
            let (id, text) = pending.pop().ok_or(FAILURE)?;
            files.get_mut(id).ok_or(FAILURE)?.key.clone_from(&prior.key);
            put(&prior.key, text)?;
            return Ok(files);
        }
        if old.files.is_empty() {
            match Storage::get_item(ROOT) {
                // Mark the first save so interrupted staging can be
                // distinguished from a missing index on restart.
                None => put(ROOT, "[]".into())?,
                // Make room for staging without losing the old array.
                Some(legacy) if !legacy.starts_with("z:") && legacy.len() >= SMALL => {
                    put(ROOT, pack(legacy)?)?;
                }
                _ => {}
            }
        }

        let mut staged = Vec::new();
        let commit = (|| {
            for (id, text) in pending {
                let key = &files.get(id).ok_or(FAILURE)?.key;
                put(key, text)?;
                staged.push(key);
            }
            put(ROOT, root)
        })();
        if let Err(error) = commit {
            for key in staged {
                Storage::remove_item(key);
            }
            return Err(error);
        }
        for (id, part) in old.files.iter() {
            if files.get(id) != Some(part) {
                Storage::remove_item(&part.key);
            }
        }
        Ok(files)
    }
}
