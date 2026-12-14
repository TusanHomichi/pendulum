//! Composed kit documents decoded as Pendulum's serde types.

use std::collections::BTreeMap;

use kit_pack::loader::Content;
use pendulum_schema::spec::FAMILIES;
use serde::de::DeserializeOwned;

use super::ContentError;

/// Every record of table document `doc` by id (empty when the root has no
/// such file).
pub(crate) fn table<T: DeserializeOwned>(
    content: &Content,
    doc: &str,
) -> Result<BTreeMap<String, T>, ContentError> {
    if content.get(doc).is_none() {
        return Ok(BTreeMap::new());
    }
    #[cfg(test)]
    decode_counts::record(doc);
    let rows = content
        .rows::<T>(doc)
        .map_err(|error| ContentError::Decode {
            doc: doc.to_owned(),
            message: error.to_string(),
        })?;
    Ok(rows
        .into_iter()
        .map(|(key, row)| (key.name(), row))
        .collect())
}

/// The directory of family `family`.
fn family_dir(family: &str) -> &'static str {
    FAMILIES
        .iter()
        .find(|(doc, _)| *doc == family)
        .map(|(_, dir)| *dir)
        .unwrap_or_else(|| panic!("{family} is not a Pendulum family"))
}

/// Every member of family `family` as `(pack path, value)`, in path order.
pub(crate) fn family_docs<T: DeserializeOwned>(
    content: &Content,
    family: &str,
) -> Result<Vec<(String, T)>, ContentError> {
    let dir = family_dir(family);
    let mut out = Vec::new();
    for (name, composed) in content.doc_names() {
        let Some(rest) = name.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) else {
            continue;
        };
        if rest.contains('/') {
            return Err(ContentError::Decode {
                doc: name.to_owned(),
                message: format!("nested member under '{dir}/' is not allowed"),
            });
        }
        let decode_error = |message: String| ContentError::Decode {
            doc: name.to_owned(),
            message,
        };
        if !composed {
            return Err(decode_error("not composed".to_owned()));
        }
        #[cfg(test)]
        decode_counts::record(name);
        let decoded = content
            .decode_as(name)
            .map_err(|e| decode_error(e.to_string()))?;
        out.push((name.to_owned(), decoded));
    }
    Ok(out)
}

/// Every member of family `family`, keyed by the id it declares; two files
/// declaring one id fail closed.
pub(crate) fn family_values<T: DeserializeOwned>(
    content: &Content,
    family: &str,
    id: impl Fn(&T) -> String,
) -> Result<BTreeMap<String, T>, ContentError> {
    let mut out = BTreeMap::new();
    for (_, value) in family_docs::<T>(content, family)? {
        let key = id(&value);
        if out.contains_key(&key) {
            return Err(ContentError::DuplicateId {
                doc: family.to_owned(),
                id: key,
            });
        }
        out.insert(key, value);
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod decode_counts {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    thread_local! {
        static COUNTS: RefCell<BTreeMap<String, usize>> = const { RefCell::new(BTreeMap::new()) };
    }

    pub(super) fn record(doc: &str) {
        COUNTS.with(|counts| {
            *counts.borrow_mut().entry(doc.to_owned()).or_default() += 1;
        });
    }

    pub(crate) fn reset() {
        COUNTS.with(|counts| counts.borrow_mut().clear());
    }

    pub(crate) fn snapshot() -> BTreeMap<String, usize> {
        COUNTS.with(|counts| counts.borrow().clone())
    }
}
