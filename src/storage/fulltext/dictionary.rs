//! Content-addressed, immutable Jieba dictionaries. The DD stores a bounded
//! overlay and rollback snapshots. Only the current digest belongs in BM25 keys.
use crate::error::catalog::ER_WRONG_ARGUMENTS;
use crate::types::QueryError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) const BASE_SHA256: &str =
    "94f0781f24cee3b85cb256684c29654991e0a822db128dcf9dade2b7c3c8606a";
const INDUSTRIAL: &str = include_str!("industrial-v1.txt");
const HISTORY: usize = 4;
const MAX_BYTES: usize = 8192;
const MAX_TERMS: usize = 256;
const DEFAULT_FREQ: u32 = 100_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub(crate) profile: String,
    pub(crate) words: String,
    pub(crate) version: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dictionary {
    pub(crate) current: Arc<Revision>,
    pub(crate) previous: Vec<Arc<Revision>>,
}

// The query-local BM25 cache formats metadata in its key. A digest
// identifies the active terms without copying historical word lists.
impl std::fmt::Debug for Dictionary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JiebaDictionary")
            .field("version", &self.current.version)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Set(Arc<Revision>),
    Restore(String),
}

#[derive(Default)]
pub(crate) struct Options {
    profile: Option<String>,
    words: Option<String>,
    version: Option<String>,
}

impl Options {
    pub(crate) fn set(&mut self, name: &str, value: String) -> Result<(), &'static str> {
        let field = match name {
            "dictionary" => &mut self.profile,
            "user_dictionary" => &mut self.words,
            "dictionary_version" => &mut self.version,
            _ => return Err("Unknown Jieba dictionary option"),
        };
        if field.replace(value).is_some() {
            return Err("Duplicate Jieba dictionary option");
        }
        Ok(())
    }

    pub(crate) fn finish(self, rebuild: bool) -> Result<Option<Change>, &'static str> {
        if let Some(id) = &self.version {
            if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err("dictionary_version requires a 64-digit hexadecimal digest");
            }
        }
        if self.profile.is_none() && self.words.is_none() {
            return match self.version {
                Some(v) if rebuild => Ok(Some(Change::Restore(v.to_ascii_lowercase()))),
                Some(_) => Err("A dictionary_version pin requires a dictionary definition"),
                None => Ok(None),
            };
        }
        if self.words.as_ref().is_some_and(|s| s.trim().is_empty()) {
            return Err("Empty user_dictionary; use dictionary='default' to reset");
        }
        let rev = Revision::new(
            &self.profile.unwrap_or_else(|| "default".into()),
            &self.words.unwrap_or_default(),
        )?;
        if self
            .version
            .is_some_and(|v| !v.eq_ignore_ascii_case(&rev.version))
        {
            return Err("Jieba dictionary_version does not match the supplied dictionary");
        }
        Ok(Some(Change::Set(Arc::new(rev))))
    }
}

// Jieba 0.12.1's ideograph blocks. The mixed-script scanner handles codes,
// kana and Hangul separately, so accepting them here would silently do nothing.
fn is_dictionary_char(c: char) -> bool {
    c.is_alphanumeric()
        && matches!(c as u32,
        0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff |
        0x20000..=0x2a6df | 0x2a700..=0x2ebef | 0x2f800..=0x2fa1f)
}

fn entries(text: &str) -> Result<BTreeMap<&str, u32>, &'static str> {
    if text.len() > MAX_BYTES {
        return Err("Jieba overlay exceeds 8192 bytes");
    }
    let mut result = BTreeMap::new();
    for entry in text.split_whitespace() {
        let (word, freq) = match entry.split_once(':') {
            None => (entry, DEFAULT_FREQ),
            Some((word, raw)) => {
                let freq = raw
                    .parse::<u32>()
                    .ok()
                    .filter(|f| *f <= 1_000_000 && raw.bytes().all(|b| b.is_ascii_digit()))
                    .ok_or("Jieba frequency must be an integer from 0 to 1000000")?;
                (word, freq)
            }
        };
        if word.is_empty() || word.chars().count() > 64 || !word.chars().all(is_dictionary_char) {
            return Err("Jieba dictionary words require 1 to 64 Han characters");
        }
        if result.insert(word, freq).is_some() {
            return Err("Duplicate Jieba dictionary word");
        }
        if result.len() > MAX_TERMS {
            return Err("Jieba overlay exceeds 256 entries");
        }
    }
    Ok(result)
}

impl Revision {
    fn new(profile: &str, text: &str) -> Result<Self, &'static str> {
        let profile = profile.to_ascii_lowercase();
        if !matches!(profile.as_str(), "default" | "industrial") {
            return Err("Unknown Jieba dictionary; expected default or industrial");
        }
        let words = entries(text)?
            .into_iter()
            .map(|(w, f)| format!("{w}:{f}"))
            .collect::<Vec<_>>()
            .join(" ");
        if words.len() > MAX_BYTES {
            return Err("Canonical Jieba overlay exceeds 8192 bytes");
        }
        let mut hash = Sha256::new();
        hash.update(b"wodenbase-jieba-v1\0");
        hash.update(BASE_SHA256);
        hash.update(profile.as_bytes());
        if profile == "industrial" {
            hash.update(INDUSTRIAL.as_bytes());
        }
        hash.update([0]);
        hash.update(words.as_bytes());
        Ok(Self {
            profile,
            words,
            version: format!("{:x}", hash.finalize()),
        })
    }

    pub(crate) fn base() -> &'static Arc<Self> {
        static BASE: std::sync::OnceLock<Arc<Revision>> = std::sync::OnceLock::new();
        BASE.get_or_init(|| Arc::new(Self::new("default", "").expect("empty built-in overlay")))
    }

    fn valid(&self) -> bool {
        Self::new(&self.profile, &self.words).as_ref() == Ok(self)
    }

    pub(crate) fn apply(&self, engine: &mut jieba_rs::Jieba) -> Result<(), QueryError> {
        if !self.valid() {
            return Err(ER_WRONG_ARGUMENTS.error("Invalid Jieba dictionary fingerprint"));
        }
        if self.profile == "industrial" {
            for line in INDUSTRIAL.lines() {
                let (word, freq) = line
                    .split_once(' ')
                    .and_then(|(w, f)| Some((w, f.parse::<usize>().ok()?)))
                    .ok_or_else(|| {
                        ER_WRONG_ARGUMENTS.error("Invalid embedded industrial dictionary")
                    })?;
                engine.add_word(word, Some(freq), None);
            }
        }
        for (word, freq) in entries(&self.words).map_err(|msg| ER_WRONG_ARGUMENTS.error(msg))? {
            engine.add_word(word, Some(freq as usize), None);
        }
        Ok(())
    }
}

impl Dictionary {
    pub(crate) fn initial(current: Arc<Revision>) -> Arc<Self> {
        Arc::new(Self {
            current,
            previous: Vec::new(),
        })
    }

    pub(crate) fn valid(&self) -> bool {
        self.current.valid()
            && self.previous.len() <= HISTORY
            && self.previous.iter().enumerate().all(|(i, r)| {
                r.valid()
                    && r.version != self.current.version
                    && self.previous[..i].iter().all(|p| p.version != r.version)
            })
    }

    pub(crate) fn replace(&self, change: &Change) -> Result<Arc<Self>, QueryError> {
        let current = match change {
            Change::Set(rev) if rev.valid() => rev.clone(),
            Change::Set(_) => return Err(ER_WRONG_ARGUMENTS.error("Invalid Jieba dictionary")),
            Change::Restore(id) => std::iter::once(&self.current)
                .chain(&self.previous)
                .find(|r| r.version == *id)
                .cloned()
                .ok_or_else(|| {
                    ER_WRONG_ARGUMENTS.error("Unknown Jieba dictionary_version for this index")
                })?,
        };
        let previous = std::iter::once(&self.current)
            .chain(&self.previous)
            .filter(|r| r.version != current.version)
            .take(HISTORY)
            .cloned()
            .collect();
        Ok(Arc::new(Self { current, previous }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jieba_dictionary_canonical_order_frequency_history_and_corruption() {
        let a = Revision::new("INDUSTRIAL", "驱动轴  伺服电机:001").unwrap();
        let b = Revision::new("industrial", "伺服电机:1\n驱动轴:100000").unwrap();
        assert_eq!(a, b);
        assert_ne!(
            a.version,
            Revision::new("default", &a.words).unwrap().version
        );
        assert_ne!(
            a.version,
            Revision::new("industrial", "驱动轴 伺服电机:0")
                .unwrap()
                .version
        );
        let mut history = Dictionary::initial(Arc::new(a));
        let initial = history.current.version.clone();
        for freq in 2..=7 {
            let r = Revision::new("industrial", &format!("驱动轴:{freq}")).unwrap();
            history = history.replace(&Change::Set(Arc::new(r))).unwrap();
            assert!(history.valid());
            assert_eq!(
                history
                    .replace(&Change::Restore(history.current.version.clone()))
                    .unwrap(),
                history
            );
        }
        assert_eq!(history.previous.len(), 4);
        assert!(history.replace(&Change::Restore(initial)).is_err());
        let restored = history
            .replace(&Change::Restore(history.previous[2].version.clone()))
            .unwrap();
        assert_eq!(restored.previous[0], history.current);
        assert_eq!(restored.current, history.previous[2]);
        assert!(restored.valid());
        let mut bad = (*restored).clone();
        Arc::make_mut(&mut bad.previous[0]).words.push('甲');
        assert!(!bad.valid());
        let mut bad = (*restored).clone();
        Arc::make_mut(&mut bad.current).version.clear();
        assert!(!bad.valid());
    }

    #[test]
    fn jieba_dictionary_input_bounds_and_industrial_profile() {
        let mut terms = BTreeMap::new();
        for line in INDUSTRIAL.lines() {
            let (word, freq) = line.split_once(' ').unwrap();
            assert!(terms.insert(word, freq).is_none());
            assert!(entries(&format!("{word}:{freq}")).is_ok());
        }
        assert_eq!(terms.len(), 52);
        assert_eq!(
            format!("{:x}", Sha256::digest(INDUSTRIAL.as_bytes())),
            "94ca8d4f1d4cbaec77aeeed9b6d1bec570eebb4721a654c14515469d6ff0cab7"
        );
        assert!(entries(&"词".repeat(65)).is_err());
        assert!(entries(&" ".repeat(MAX_BYTES + 1)).is_err());
        assert!(entries("中文:0 轴:1000000").is_ok());
        let words = (0..257)
            .map(|i| char::from_u32(0x4e00 + i).unwrap().to_string())
            .collect::<Vec<_>>();
        assert!(entries(&words[..256].join(" ")).is_ok());
        assert!(entries(&words.join(" ")).is_err());
        let expanded = words
            .iter()
            .take(220)
            .map(|w| format!("{w}{}", "中".repeat(10)))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(expanded.len() <= MAX_BYTES);
        assert!(Revision::new("default", &expanded).is_err());
    }
}
