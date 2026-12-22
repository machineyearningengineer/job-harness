//! Shrink oversized results without losing the outcome, identities or the way back to the rest.
use super::invalid;
use serde_json::{Value, json};

pub(super) const LIMIT: usize = 32_768;
const FLOOR: usize = 1_024;
const NOTICE: &str = "Shortened to fit 32 KiB; omitted lists what was cut. Follow next_offset or checkpoint_page, or call that tool alone. Committed writes stay committed: replaying one with the same idempotency_key returns its result.";
/// Lists that a sibling `page` counts, so cutting one moves its next_offset.
const PAGED: [&str; 7] = [
    "matches",
    "events",
    "items",
    "notes",
    "attempts",
    "unresolved_attempts",
    "communications",
];
const LISTS: [&str; 4] = ["remaining", "cursors", "evidence", "completed"];

fn size(value: &Value) -> usize {
    value.to_string().len()
}

/// Reads `check_inbox` again with a smaller limit; the index names its batch step.
pub(super) type Reread<'a> = &'a dyn Fn(Option<usize>, u64) -> Option<Value>;

/// Keep `out` within `LIMIT`. `tools` names each batch step's tool; it is empty for direct calls.
pub(super) fn bounded(name: &str, tools: &[String], mut out: Value, reread: Reread) -> Value {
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
        if name == "check_inbox" {
            narrow(&mut out, LIMIT - 512, &|limit| reread(None, limit));
        }
        if size(&out) <= LIMIT {
            return out;
        }
        shrink(name, &mut out, LIMIT - 512);
    } else {
        batch(tools, &mut out, reread);
    }
    if out["data"].is_object() {
        out["data"]["message"] = json!(NOTICE);
    }
    out
}

/// The inbox pages whole threads and offers only the archive targets it displays, so ask it
/// for a smaller page instead of cutting one.
fn narrow(out: &mut Value, budget: usize, read: &dyn Fn(u64) -> Option<Value>) {
    loop {
        // One limit pages all three lists. Aim under the budget: every read costs time.
        let data = &out["data"];
        let shown = [
            &data["communications"],
            &data["attention"]["items"],
            &data["archive_actions"],
        ]
        .map(|list| list.as_array().map_or(0, Vec::len));
        let shown = shown.into_iter().max().unwrap_or(0);
        if size(out) <= budget || shown <= 1 {
            return;
        }
        let limit = (shown * budget * 4 / (size(out) * 5)).clamp(1, shown - 1) as u64;
        match read(limit) {
            Some(page) if page["ok"] == true => *out = page,
            _ => return,
        }
    }
}

/// Keep steps whole, smallest first, while every later step can still have `FLOOR` bytes.
fn batch(tools: &[String], out: &mut Value, reread: Reread) {
    if size(&out["next"]) > 4096 {
        out["next"] = json!([]);
    }
    let whole = size(out);
    let failed = out["data"]["failed_step"].clone();
    let Some(rows) = out["data"]["results"].as_array_mut() else {
        return shrink("", out, LIMIT - 512);
    };
    let results: usize = rows.iter().map(|row| size(&row["result"])).sum();
    let mut left = LIMIT.saturating_sub(whole - results + 512);
    let mut order: Vec<_> = (0..rows.len()).collect();
    // The failure explains what to do next, so it is served first.
    order.sort_by_key(|&i| (rows[i]["id"] != failed, size(&rows[i])));
    for (done, &i) in order.iter().enumerate() {
        let rest = order.len() - done - 1;
        let share = left / (rest + 1);
        let tool = tools.get(i).map_or("", String::as_str);
        let result = &mut rows[i]["result"];
        if size(result) > left.saturating_sub(rest * FLOOR) {
            if tool == "check_inbox" {
                narrow(result, share, &|limit| reread(Some(i), limit));
            }
            shrink(tool, result, share);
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
    if let Some(key) = file_text(name)
        && out["data"][key].is_string()
        && out["data"].get("next_offset").is_none()
    {
        let frame = size(out) - size(&out["data"][key]) + 64;
        return page(name, out, 0, budget.saturating_sub(frame).max(256));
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

/// Halve the largest list or long text until `data` fits, recording each cut in `omitted`.
fn trim(data: &mut Value, budget: usize) {
    if !data.is_object() {
        return;
    }
    let budget = budget.saturating_sub(256);
    let mut omitted = json!({});
    while size(data) + size(&omitted) > budget {
        // Below this, cutting saves less than recording the cut.
        let mut largest = (512, String::new());
        find_largest(data, "", &mut largest);
        let path = largest.1;
        match data.pointer_mut(&path) {
            Some(Value::Array(list)) => {
                let total = list.len();
                list.truncate(total / 2);
                let returned = list.len();
                let first = &omitted[&path]["total"];
                let total = if first.is_null() {
                    json!(total)
                } else {
                    first.clone()
                };
                omitted[&path] = json!({"returned":returned,"total":total});
                continue_page(data, &path, returned);
            }
            Some(Value::String(text)) => {
                let total = text.len();
                let mut end = total / 2;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                let first = &omitted[&path]["total_bytes"];
                let total = if first.is_null() {
                    json!(total)
                } else {
                    first.clone()
                };
                omitted[&path] = json!({"returned_bytes":end,"total_bytes":total});
            }
            _ => break,
        }
    }
    // Nothing long is left to cut: drop the largest fields, which keeps identities.
    while size(data) + size(&omitted) > budget {
        let fields = data.as_object_mut().unwrap();
        let Some(key) = fields
            .iter()
            .max_by_key(|(_, value)| size(value))
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        fields.remove(&key);
        omitted
            .as_object_mut()
            .unwrap()
            .retain(|path, _| !path.starts_with(&format!("/{key}/")));
        omitted[format!("/{key}")] = json!("dropped");
        // With no row returned, the page starts over at the row it began with.
        continue_page(data, &format!("/{key}"), 0);
    }
    data["truncated"] = json!(true);
    if omitted != json!({}) {
        data["omitted"] = omitted;
    }
}
/// A cut page continues at the first row it lost.
fn continue_page(data: &mut Value, path: &str, returned: usize) {
    let (parent, key) = path.rsplit_once('/').unwrap_or_default();
    if PAGED.contains(&key)
        && let Some(page) = data.pointer_mut(parent).and_then(|p| p.get_mut("page"))
        && let Some(offset) = page["offset"].as_u64()
    {
        page["next_offset"] = json!(offset + returned as u64);
        if let Some(more) = page.get_mut("has_more") {
            *more = json!(true);
        }
    }
}
fn find_largest(value: &Value, at: &str, largest: &mut (usize, String)) {
    let mut offer = |bytes: usize| {
        if bytes > largest.0 {
            *largest = (bytes, at.into());
        }
    };
    match value {
        Value::String(_) => offer(size(value)),
        Value::Array(rows) => {
            if rows.len() > 1 {
                offer(size(value));
            }
            for (i, row) in rows.iter().enumerate() {
                find_largest(row, &format!("{at}/{i}"), largest);
            }
        }
        Value::Object(map) => {
            for (key, child) in map {
                let key = key.replace('~', "~0").replace('/', "~1");
                find_largest(child, &format!("{at}/{key}"), largest);
            }
        }
        _ => {}
    }
}

fn file_text(name: &str) -> Option<&'static str> {
    match name {
        "read_record" => Some("text"),
        "read_artifact" => Some("content_base64"),
        _ => None,
    }
}
/// Page file text from a byte `offset`, keeping the encoded text within `budget`.
pub(super) fn page(name: &str, out: &mut Value, offset: u64, budget: usize) {
    let Some(key) = file_text(name) else {
        return;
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
    loop {
        let encoded = size(&json!(&text[start..end]));
        if encoded <= budget || end == start {
            break;
        }
        end = start + ((end - start) * budget / encoded).min(end - start - 1);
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
            &|_, _| None,
        );
        assert_eq!(out["data"]["permits"], permits);
        assert_eq!(out["data"]["ready_for_single_archive"], true);
        assert!(size(&out) < 41000);
        let out = bounded(
            "begin_submission",
            &[],
            json!({"ok":true,"data":{"ready_for_single_submit":true,"attempt_id":"a1","packet":{"packet_id":"p1","blob":"b".repeat(50000)}}}),
            &|_, _| None,
        );
        assert_eq!(
            out["data"],
            json!({"attempt_id":"a1","ready_for_single_submit":true,"packet_id":"p1","status":"submitting"})
        );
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
                let result = bounded(name, &[], out, &|_, _| None);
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
    fn data_that_cannot_be_cut_is_dropped_by_name() {
        let many: serde_json::Map<_, _> = (0..2000)
            .map(|i| (format!("k{i}"), json!(["abcdefgh", "ijklmnop"])))
            .collect();
        let out = bounded(
            "prepare_application",
            &[],
            json!({"schema_version":2,"ok":true,"data":{"attempt_id":"a1","many":many,"text":"x".repeat(60000)},"error":null,"next":[]}),
            &|_, _| None,
        );
        assert_eq!(out["data"]["attempt_id"], "a1");
        assert_eq!(out["data"]["truncated"], true);
        assert_eq!(out["data"]["omitted"]["/many"], "dropped");
        assert_eq!(out["data"]["omitted"]["/text"]["total_bytes"], 60000);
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
            let out = bounded("get_run", &[], out, &|_, _| None);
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
