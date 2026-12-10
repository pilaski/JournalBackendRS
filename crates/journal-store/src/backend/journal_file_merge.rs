//! A three-way merge of small JSON files (`.journal.json`,
//! `.repository.json`) changed on two devices.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value};

/// Merges two edits of a JSON object file against their common base.
///
/// Key by key: a side that did not change a key yields to the side that did.
/// Lists of strings (favourites, pinned) are merged as lists -- removals from
/// either side stick, additions from both are kept in place -- and lists of
/// objects with a `folder` key (journals) are merged per folder. Where both
/// sides changed the same scalar differently, ours wins.
///
/// Returns `None` if either side is not a JSON object.
pub fn merge(base: Option<&[u8]>, ours: &[u8], theirs: &[u8]) -> Option<Vec<u8>> {
    let mine = object(ours)?;
    let other = object(theirs)?;
    let start = base.and_then(object).map(Value::Object);
    let merged = value(start.as_ref(), Some(&Value::Object(mine)), Some(&Value::Object(other)))?;
    matches!(merged, Value::Object(_)).then(|| crate::swift_json::value_to_pretty_sorted(&merged))
}

fn object(data: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice(data).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Merges one value. `None` is "absent".
pub(crate) fn value(base: Option<&Value>, ours: Option<&Value>, theirs: Option<&Value>) -> Option<Value> {
    if ours == theirs {
        return ours.cloned();
    }
    if ours == base {
        return theirs.cloned();
    }
    if theirs == base {
        return ours.cloned();
    }
    match (ours, theirs) {
        (Some(Value::Object(o)), Some(Value::Object(t))) => {
            let b = match base {
                Some(Value::Object(b)) => Some(b),
                _ => None,
            };
            Some(Value::Object(dictionary(b, o, t)))
        }
        (Some(Value::Array(o)), Some(Value::Array(t))) => {
            if let (Some(o), Some(t)) = (strings(o), strings(t)) {
                let b = match base {
                    Some(Value::Array(b)) => strings(b).unwrap_or_default(),
                    _ => Vec::new(),
                };
                return Some(Value::Array(list(&b, &o, &t).into_iter().map(Value::String).collect()));
            }
            if is_folder_list(o) && is_folder_list(t) {
                let b = match base {
                    Some(Value::Array(b)) => b.clone(),
                    _ => Vec::new(),
                };
                return Some(Value::Array(folders(&b, o, t)));
            }
            ours.cloned()
        }
        _ => ours.cloned(),
    }
}

fn dictionary(base: Option<&Map<String, Value>>, ours: &Map<String, Value>, theirs: &Map<String, Value>) -> Map<String, Value> {
    let mut keys: BTreeSet<&String> = ours.keys().chain(theirs.keys()).collect();
    if let Some(base) = base {
        keys.extend(base.keys());
    }
    let mut result = Map::new();
    for key in keys {
        if let Some(merged) = value(base.and_then(|b| b.get(key)), ours.get(key), theirs.get(key)) {
            result.insert(key.clone(), merged);
        }
    }
    result
}

fn strings(values: &[Value]) -> Option<Vec<String>> {
    values.iter().map(|v| v.as_str().map(str::to_owned)).collect()
}

fn is_folder_list(values: &[Value]) -> bool {
    values.iter().all(|v| v.get("folder").is_some_and(Value::is_string))
}

/// Merges two edits of an ordered list of names.
///
/// A name removed on either side is gone. The order of the side that
/// reordered the kept names wins (ours, if both or neither did). Names added
/// on the other side are inserted before the first kept name that follows
/// them there, or at the end.
pub fn list(base: &[String], ours: &[String], theirs: &[String]) -> Vec<String> {
    let base_set: HashSet<&String> = base.iter().collect();
    let ours_set: HashSet<&String> = ours.iter().collect();
    let theirs_set: HashSet<&String> = theirs.iter().collect();
    let removed: HashSet<&String> = base_set
        .iter()
        .filter(|n| !ours_set.contains(**n) || !theirs_set.contains(**n))
        .copied()
        .collect();
    let kept: Vec<&String> = base.iter().filter(|n| ours_set.contains(n) && theirs_set.contains(n)).collect();
    let reordered = |side: &[String]| side.iter().filter(|n| kept.contains(n)).collect::<Vec<_>>() != kept;
    let (primary, secondary) = if reordered(theirs) && !reordered(ours) { (theirs, ours) } else { (ours, theirs) };

    let mut result: Vec<String> = Vec::new();
    for name in primary {
        if !removed.contains(name) && !result.contains(name) {
            result.push(name.clone());
        }
    }
    let added: Vec<(usize, &String)> = secondary
        .iter()
        .enumerate()
        .filter(|(_, n)| !removed.contains(n) && !result.contains(n))
        .collect();
    for (index, name) in added {
        let after = secondary[index + 1..].iter().find(|n| result.contains(n));
        match after.and_then(|a| result.iter().position(|r| r == a)) {
            Some(at) => result.insert(at, name.clone()),
            None => result.push(name.clone()),
        }
    }
    result
}

/// Merges two edits of a list of `{"folder": …}` objects, by folder.
fn folders(base: &[Value], ours: &[Value], theirs: &[Value]) -> Vec<Value> {
    fn by_folder(list: &[Value]) -> HashMap<String, &Value> {
        let mut map = HashMap::new();
        for item in list {
            if let Some(folder) = item.get("folder").and_then(Value::as_str) {
                map.entry(folder.to_owned()).or_insert(item);
            }
        }
        map
    }
    fn names(list: &[Value]) -> Vec<String> {
        list.iter().filter_map(|i| i.get("folder").and_then(Value::as_str).map(str::to_owned)).collect()
    }
    let (b, o, t) = (by_folder(base), by_folder(ours), by_folder(theirs));
    list(&names(base), &names(ours), &names(theirs))
        .into_iter()
        .filter_map(|folder| {
            value(b.get(&folder).copied(), o.get(&folder).copied(), t.get(&folder).copied())
                .filter(Value::is_object)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn list_merge_keeps_both_additions_and_removals() {
        let merged = list(&names(&["a", "b", "c"]), &names(&["a", "c", "x"]), &names(&["y", "a", "b", "c"]));
        assert_eq!(merged, names(&["y", "a", "c", "x"]));
    }

    #[test]
    fn merges_keys_changed_on_different_sides() {
        let base = br#"{"name":"A","tint":"red"}"#;
        let ours = br#"{"name":"B","tint":"red"}"#;
        let theirs = br#"{"name":"A","tint":"blue"}"#;
        let merged: Value = serde_json::from_slice(&merge(Some(base), ours, theirs).unwrap()).unwrap();
        assert_eq!(merged["name"], "B");
        assert_eq!(merged["tint"], "blue");
    }
}
