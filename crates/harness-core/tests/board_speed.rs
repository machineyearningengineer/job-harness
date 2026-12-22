use job_harness_core::{Engine, contracts};
use serde_json::json;
use std::fs;

/// The desktop board loads `bootstrap` + `review_queue` on every launch. Both
/// parse every record, so per-record work (once a regex compile per date) made a
/// 1,500-record ledger take ~0.5 s per call in release. The budget is loose for
/// debug builds and slow CI disks; the old code took several times longer.
///
/// It has its own test binary because cargo runs binaries one at a time. Beside
/// the other core tests, a busy CI machine more than doubled the time and
/// failed unchanged code.
#[test]
fn board_reads_stay_fast_on_a_large_ledger() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["applications", "context/profile", "output", "config"] {
        fs::create_dir_all(dir.path().join(name)).unwrap();
    }
    fs::write(
        dir.path().join("config/career-ledger.json"),
        r#"{"schema_version":1,"timezone":"UTC","primary_cv":"output/cv.pdf"}"#,
    )
    .unwrap();
    fs::write(dir.path().join("output/cv.pdf"), b"%PDF-1.7\nfixture\n").unwrap();
    let body = "Synthetic vacancy text. ".repeat(200);
    for i in 0..1500 {
        let stage = ["saved", "applied", "screening", "closed"][i % 4];
        let tracking = json!({"stage":stage,"company":format!("Company {i}"),"checked":"2026-11-01","submitted_at":"2026-10-30","vacancy_url":format!("https://jobs.example.com/{i}"),"next_action":"Review"});
        fs::write(
            dir.path()
                .join(format!("applications/2026-11-01-company-{i:04}.md")),
            format!("# Company {i} — Engineer\n\n<!-- tracking\n{tracking:#}\n-->\n\n{body}\n"),
        )
        .unwrap();
    }
    let h = Engine::open(dir.path()).unwrap();
    for (tool, args) in [
        (
            "bootstrap",
            json!({"operation":"daily_check","capabilities":[]}),
        ),
        ("review_queue", json!({"limit":50})),
    ] {
        let warm = h.call(tool, &args);
        assert_eq!(warm["ok"], true, "{tool}: {warm}");
        let started = std::time::Instant::now();
        let result = h.call(tool, &args);
        let elapsed = started.elapsed();
        assert_eq!(result["ok"], true, "{tool}: {result}");
        contracts::validate(&contracts::specs()[tool]["outputSchema"], &result).unwrap();
        let budget = if cfg!(debug_assertions) { 3000 } else { 300 };
        assert!(
            elapsed.as_millis() < budget,
            "{tool} took {elapsed:?} on 1,500 records"
        );
    }
}
