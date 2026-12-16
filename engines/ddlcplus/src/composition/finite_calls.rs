//! Resolve only the verified prefix + str(persistent.counter) call bytecode.
use super::blocks::{array, int};
use std::collections::BTreeMap;
use vnab_unity::Value;
pub(super) fn targets(expression: &Value, blocks: &BTreeMap<String, Value>) -> Option<(String, Vec<(String, i64)>)> {
    let code = array(expression, "instructions");
    if code.len() != 7 || !code.iter().zip([18, 7, 22, 1, 1, 8, 3]).all(|(v, k)| int(v, "type") == k) {
        return None;
    }
    let strings = array(expression, "constantStrings");
    let string = |i: usize| strings.get(int(&code[i], "argumentIndex") as usize).and_then(Value::as_str);
    let prefix = string(0)?;
    let root = string(1)?;
    let member = string(2)?;
    if root != "persistent" || !["monika_reload", "current_monikatopic"].contains(&member) || string(5)? != "str" || prefix.is_empty() {
        return None;
    }
    let floats = array(expression, "constantFloats");
    if floats.get(int(&code[3], "argumentIndex") as usize).and_then(super::placement::scalar) != Some(1.)
        || floats.get(int(&code[4], "argumentIndex") as usize).and_then(super::placement::scalar) != Some(0.)
    {
        return None;
    }
    let candidates: Vec<_> = blocks
        .iter()
        .filter_map(|(key, block)| {
            let suffix = key.strip_prefix(prefix)?;
            if suffix.is_empty() || !suffix.bytes().all(|c| c.is_ascii_digit()) || int(block, "isMainLabel") == 0 {
                return None;
            }
            Some((key.clone(), suffix.parse().ok()?))
        })
        .collect();
    if candidates.is_empty() || candidates.len() > 128 {
        return None;
    }
    Some((format!("{root}.{member}"), candidates))
}
