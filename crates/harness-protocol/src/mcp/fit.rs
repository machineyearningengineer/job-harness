//! Shrink oversized results without losing the outcome, identities or the way back to the rest.
use super::invalid;
use serde_json::{Value, json};

pub(super) const LIMIT: usize = 32_768;
const NOTICE: &str = "Shortened to fit 32 KiB. Follow next_offset or checkpoint_page, page with offset/limit, or call the tool alone for the rest. Committed writes stay committed: replaying one with the same idempotency_key returns its result.";
const LISTS: [&str; 4] = ["remaining", "cursors", "evidence", "completed"];

fn size(value: &Value) -> usize {
    value.to_string().len()
}

/// Keep `out` within `LIMIT`. `tools` names each batch step's tool; it is empty for direct calls.
pub(super) fn bounded(name: &str, tools: &[String], mut out: Value) -> Value {
    if size(&out) <= LIMIT {
        return out;
    }
    // The engine bounds the permits themselves at 40,000 encoded bytes before
    // committing. A replay intentionally cannot reissue them.
    if out["data"]["ready_for_single_archive"] == true {
        out["data"] = json!({"permits":out["data"]["permits"],"ready_for_single_archive":true,"plan_id":out["data"]["plan_id"]});
        out["next"] = json!([]);
        return out;
    }
    if out["data"]["ready_for_single_submit"] == true {
        out["data"] = json!({"attempt_id":out["data"]["attempt_id"],"ready_for_single_submit":true,"packet_id":out["data"]["packet"]["packet_id"],"status":"submitting"});
        out["next"] = json!([]);
        return out;
    }
    if tools.is_empty() {
        shrink(name, &mut out, LIMIT - 512);
    } else {
        batch(tools, &mut out);
    }
    if out["data"].is_object() {
        out["data"]["message"] = json!(NOTICE);
    }
    out
}

/// Keep small steps whole and give larger ones what remains.
fn batch(tools: &[String], out: &mut Value) {
    if size(&out["next"]) > 4096 {
        out["next"] = json!([]);
    }
    let failed = out["data"]["failed_step"].clone();
    let Some(rows) = out["data"]["results"].as_array_mut() else {
        return shrink("", out, LIMIT - 512);
    };
    let mut order: Vec<_> = (0..rows.len()).collect();
    // The failure explains what to do next, so it is served first.
    order.sort_by_key(|&i| (rows[i]["id"] != failed, size(&rows[i])));
    let mut left = LIMIT - 5120 - rows.len() * 160;
    for (done, &i) in order.iter().enumerate() {
        let share = left / (order.len() - done);
        let result = &mut rows[i]["result"];
        if size(result) > share {
            shrink(tools.get(i).map_or("", String::as_str), result, share);
        }
        left = left.saturating_sub(size(result));
    }
    out["data"]["truncated"] = json!(true);
}

/// Shrink one envelope to about `budget` bytes, marking what was left out.
fn shrink(name: &str, out: &mut Value, budget: usize) {
    if size(out) <= budget {
        return;
    }
    if size(&out["next"]) > budget / 4 {
        out["next"] = json!([]);
    }
    // A page cut by the caller's own offset keeps its continuation; only unpaged results are cut here.
    if matches!(name, "read_record" | "read_artifact")
        && budget > 2048
        && out["data"].get("next_offset").is_none()
    {
        return page(name, out, 0, budget - 1024);
    }
    if name == "get_run" && out["data"]["checkpoint"].is_object() && budget > 4096 {
        let checkpoint = out["data"]["checkpoint"].take();
        if out["data"].get("checkpoint_page").is_some() {
            let room = budget.saturating_sub(size(&checkpoint) + 512);
            trim(&mut out["data"], room);
            out["data"]["checkpoint"] = checkpoint;
            return;
        }
        if size(out) > budget / 3 {
            trim(&mut out["data"], budget / 3);
        }
        let room = budget.saturating_sub(size(out) + 256);
        out["data"]["checkpoint"] = checkpoint;
        return page_checkpoint(out, 0, room);
    }
    let data = budget.saturating_sub(size(&out["error"]) + size(&out["next"]) + 128);
    trim(&mut out["data"], data);
}

/// Cut the largest list first. If lists are not enough, keep only short top-level values.
fn trim(data: &mut Value, budget: usize) {
    if !data.is_object() {
        return;
    }
    let budget = budget.saturating_sub(256);
    let mut omitted = serde_json::Map::new();
    while size(data) + size(&json!(omitted)) > budget {
        let mut path = String::new();
        let mut largest = 0;
        largest_list(data, "", &mut path, &mut largest);
        let Some(list) = data.pointer_mut(&path).and_then(Value::as_array_mut) else {
            break;
        };
        let total = list.len();
        list.truncate(total / 2);
        let returned = list.len();
        let total = omitted
            .get(&path)
            .map_or(json!(total), |o| o["total"].clone());
        omitted.insert(path, json!({"returned":returned,"total":total}));
    }
    if size(data) + size(&json!(omitted)) > budget {
        let mut kept = 0;
        data.as_object_mut().unwrap().retain(|key, value| {
            let bytes = key.len() + size(value) + 4;
            let keep = !value.is_array() && bytes < 256 && kept + bytes < budget;
            kept += if keep { bytes } else { 0 };
            keep
        });
        omitted.clear();
    }
    data["truncated"] = json!(true);
    if !omitted.is_empty() {
        data["omitted"] = Value::Object(omitted);
    }
}
fn largest_list(value: &Value, at: &str, path: &mut String, largest: &mut usize) {
    match value {
        Value::Array(rows) => {
            if rows.len() > 1 && size(value) > *largest {
                *largest = size(value);
                *path = at.into();
            }
            for (i, row) in rows.iter().enumerate() {
                largest_list(row, &format!("{at}/{i}"), path, largest);
            }
        }
        Value::Object(map) => {
            for (key, child) in map {
                let key = key.replace('~', "~0").replace('/', "~1");
                largest_list(child, &format!("{at}/{key}"), path, largest);
            }
        }
        _ => {}
    }
}

/// Page file text from a byte `offset`, keeping the encoded text within `budget`.
pub(super) fn page(name: &str, out: &mut Value, offset: u64, budget: usize) {
    let key = match name {
        "read_record" => "text",
        "read_artifact" => "content_base64",
        _ => return,
    };
    let Some(text) = out["data"][key].as_str() else {
        return;
    };
    let start = offset as usize;
    if !text.is_char_boundary(start) {
        *out = invalid("Use the previous next_offset");
        return;
    }
    let mut end = text.len().min(start + budget.min(24_576));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    // Escaping control characters may take six bytes per byte of source.
    while size(&json!(&text[start..end])) > budget {
        end = start + (end - start) / 2;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
    }
    let more = end < text.len();
    out["data"][key] = json!(&text[start..end]);
    if more {
        out["data"]["next_offset"] = json!(end);
    }
}

/// Page the saved work lists as one sequence: remaining, cursors, evidence, then completed.
pub(super) fn page_checkpoint(out: &mut Value, offset: u64, budget: usize) {
    let Some(saved) = out["data"].get("checkpoint").filter(|c| c.is_object()) else {
        return;
    };
    let entries: Vec<_> = LISTS
        .iter()
        .flat_map(|list| {
            let rows = saved[list].as_array().cloned().unwrap_or_default();
            rows.into_iter().map(move |row| (*list, row))
        })
        .collect();
    let total = entries.len();
    let start = offset as usize;
    if start > total {
        *out = invalid("Use the previous checkpoint_page.next_offset");
        return;
    }
    let mut lists = json!({"remaining":[],"cursors":[],"evidence":[],"completed":[]});
    let (mut end, mut used) = (start, 256);
    for (list, row) in entries.into_iter().skip(start) {
        used += size(&row) + 1;
        // Always advance, even past one oversized entry.
        if used > budget && end > start {
            break;
        }
        lists[list].as_array_mut().unwrap().push(row);
        end += 1;
    }
    out["data"]["checkpoint"] = lists;
    out["data"]["checkpoint_page"] =
        json!({"offset":start,"total":total,"next_offset":(end < total).then_some(end)});
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shot_permits_survive() {
        let permits = json!([{"id":"x".repeat(39000)}]);
        let out = bounded(
            "begin_mail_archive",
            &[],
            json!({"ok":true,"data":{"ready_for_single_archive":true,"permits":permits,"archive_actions":"a".repeat(50000)}}),
        );
        assert_eq!(out["data"]["permits"], permits);
        assert_eq!(out["data"]["ready_for_single_archive"], true);
        assert!(size(&out) < 41000);
    }

    #[test]
    fn files_reassemble_from_pages() {
        for (name, key, text) in [
            ("read_record", "text", "𐐀\n\0é".repeat(10000)),
            ("read_artifact", "content_base64", "abcd".repeat(20000)),
        ] {
            let mut offset = 0;
            let mut joined = String::new();
            loop {
                let mut out = json!({"ok":true,"data":{(key):text,"sha256":"hash"}});
                page(name, &mut out, offset, 28_000);
                let result = bounded(name, &[], out);
                assert_eq!(result["data"]["sha256"], "hash");
                joined.push_str(result["data"][key].as_str().unwrap());
                let Some(next) = result["data"]["next_offset"].as_u64() else {
                    break;
                };
                assert!(next > offset);
                offset = next;
            }
            assert_eq!(joined, text);
        }
    }

    #[test]
    fn unlistable_data_keeps_its_identities() {
        let out = bounded(
            "prepare_application",
            &[],
            json!({"schema_version":2,"ok":true,"data":{"attempt_id":"a1","packet":{"blob":"x".repeat(60000)}},"error":null,"next":[]}),
        );
        assert_eq!(out["data"]["attempt_id"], "a1");
        assert_eq!(out["data"]["truncated"], true);
        assert!(size(&out) <= LIMIT);
    }

    #[test]
    fn worst_case_checkpoints_page_completely() {
        let wide = "\u{1}".repeat(2040);
        let checkpoint = json!({
            "remaining":(0..500).map(|i|format!("r{i}{}","😀".repeat(250))).collect::<Vec<_>>(),
            "completed":(0..500).map(|i|format!("c{i}{}","\u{1}".repeat(250))).collect::<Vec<_>>(),
            "cursors":(0..20).map(|i|json!({"source":format!("s{i}"),"cursor":wide})).collect::<Vec<_>>(),
            "evidence":(0..20).map(|i|format!("{i}{wide}")).collect::<Vec<_>>(),
        });
        let mut joined = json!({"remaining":[],"cursors":[],"evidence":[],"completed":[]});
        let mut offset = 0;
        loop {
            let mut out = json!({"schema_version":2,"ok":true,"data":{"run":{},"attempts":[],"checkpoint":checkpoint},"error":null,"next":[]});
            if offset > 0 {
                page_checkpoint(&mut out, offset, 20_000);
            }
            let out = bounded("get_run", &[], out);
            assert!(size(&out) <= LIMIT);
            for list in LISTS {
                let rows = out["data"]["checkpoint"][list].as_array().unwrap();
                joined[list].as_array_mut().unwrap().extend(rows.clone());
            }
            let Some(next) = out["data"]["checkpoint_page"]["next_offset"].as_u64() else {
                break;
            };
            assert!(next > offset);
            offset = next;
        }
        assert_eq!(joined, checkpoint);
    }
}
