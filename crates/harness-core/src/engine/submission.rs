//! Freeze, reserve, begin once and resolve evidence. Unknown attempts never expire.
use super::*;

fn check_daily_submission_budget(
    state: &Value,
    limit: u64,
    channel_limit: Option<(&str, u64)>,
    zone: chrono_tz::Tz,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let today = now.with_timezone(&zone).date_naive();
    let invalid = || {
        Error::new(
            "invalid_state",
            "Cannot verify the workspace daily submission cap: malformed begin history. Preserve the coordinator and reconcile it before submitting.",
        )
    };
    let attempts = state["attempts"].as_object().expect("validated attempts");
    // A journaled begin must still have its attempt and timestamp. In particular,
    // a negatively resolved attempt must not look like an unstarted cancellation.
    for event in state["events"].as_array().expect("validated events") {
        if event["tool"] == "begin_submission" {
            let id = event["result"]["attempt_id"].as_str().ok_or_else(invalid)?;
            if attempts.get(id).and_then(|a| a.get("began_at")).is_none() {
                return Err(invalid());
            }
        }
    }
    let mut used = 0;
    let mut channel_used = 0;
    for attempt in attempts.values() {
        let status = SubmissionState::parse(&attempt["status"])?;
        let stamp = match (status, attempt.get("began_at")) {
            (SubmissionState::Reserved, None) => continue,
            (SubmissionState::Cancelled, None)
                if attempt.get("evidence").is_none() && attempt.get("receipt").is_none() =>
            {
                continue;
            }
            (SubmissionState::Reserved, Some(_)) | (_, None) => return Err(invalid()),
            (_, Some(stamp)) => stamp.as_str().ok_or_else(invalid)?,
        };
        let began = chrono::DateTime::parse_from_rfc3339(stamp).map_err(|_| invalid())?;
        let began_on = began.with_timezone(&zone).date_naive();
        if began_on > today {
            return Err(invalid());
        }
        if began_on == today {
            used += 1;
            if let Some((target_channel, _)) = channel_limit {
                let attempt_channel = attempt
                    .get("channel")
                    .and_then(Value::as_str)
                    .unwrap_or("portal");
                if attempt_channel == target_channel {
                    channel_used += 1;
                }
            }
        }
    }
    if used >= limit {
        return Err(Error::new(
            "daily_submission_cap_reached",
            format!(
                "Workspace daily submission cap reached ({used}/{limit}) for {today} in {zone}"
            ),
        ));
    }
    if let Some((target_channel, ch_limit)) = channel_limit
        && channel_used >= ch_limit
    {
        return Err(Error::new(
            "daily_channel_cap_reached",
            format!(
                "Workspace daily {target_channel} cap reached ({channel_used}/{ch_limit}) for {today} in {zone}"
            ),
        ));
    }
    Ok(())
}

/// Candidate filters decidable from the vacancy identity alone. Salary,
/// location and office days come from the ad, in `check_job_terms`.
pub(super) fn check_filters(settings: &Value, packet: &Value) -> Result<()> {
    let discovery = &settings["discovery"];
    let texts = |key: &str| -> Vec<String> {
        discovery[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let url = s(packet, "vacancy_url")?;
    let host = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    for ats in texts("exclude_ats") {
        // "myworkdayjobs.com" matches that host and its subdomains; a bare name
        // such as "workday" or "greenhouse" matches within any host label.
        let entry = ats.trim().trim_matches('.').to_ascii_lowercase();
        let excluded = if entry.contains('.') {
            host == entry || host.ends_with(&format!(".{entry}"))
        } else {
            !entry.is_empty() && host.split('.').any(|label| label.contains(&entry))
        };
        if excluded {
            return Err(Error::new(
                "excluded_by_filters",
                format!("Vacancy host {host} is on an excluded applicant tracking system ({ats})"),
            ));
        }
    }
    let company = employer_key(s(packet, "company")?);
    if texts("avoid_list")
        .iter()
        .any(|avoid| employer_key(avoid) == company)
    {
        return Err(Error::new(
            "excluded_by_filters",
            "This employer is on the candidate's avoid list",
        ));
    }
    Ok(())
}

/// Company key without a trailing legal form, so "Acme Ltd" and "Acme, Inc."
/// match an avoid-list entry of "Acme".
fn employer_key(name: &str) -> String {
    const LEGAL: &str = "inc incorporated ltd limited llc llp plc corp corporation co company gmbh ag sa sas bv nv pty srl oy";
    let folded = domain::casefold(name);
    let mut words: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    while words.len() > 1
        && words
            .last()
            .is_some_and(|word| LEGAL.split(' ').any(|l| l == *word))
    {
        words.pop();
    }
    words.concat()
}

const JOB_FIELDS: [&str; 4] = [
    "salary",
    "location",
    "work_arrangement",
    "office_days_per_week",
];

/// The agent reads salary, location, arrangement and office days from the
/// frozen ad. Each must be set; "unknown" is an explicit value that passes and
/// is listed in `unchecked`. A known value outside the candidate's config is
/// refused. Returns the terms to store in the packet.
pub(super) fn check_job_terms(settings: &Value, job: Option<&Value>) -> Result<Value> {
    let missing: Vec<&str> = JOB_FIELDS
        .into_iter()
        .filter(|field| job.and_then(|job| job.get(*field)).is_none())
        .collect();
    let Some(job) = job.filter(|_| missing.is_empty()) else {
        return Err(Error::new(
            "job_fields_missing",
            format!(
                "Set job.{} from the job ad; use \"unknown\" only when the ad does not say",
                missing.join(", job.")
            ),
        ));
    };
    let discovery = &settings["discovery"];
    let refuse = |message: String| Err(Error::new("excluded_by_filters", message));
    let mut unchecked: Vec<&str> = JOB_FIELDS
        .into_iter()
        .filter(|field| job[*field] == "unknown")
        .collect();
    if let (Some(floor), Some(salary)) = (
        discovery["min_base_salary"].as_f64(),
        job["salary"].as_object(),
    ) {
        let currency = salary["currency"].as_str().unwrap_or_default();
        let top = salary
            .get("max")
            .or(salary.get("min"))
            .and_then(Value::as_f64);
        let same_currency = discovery["currency"]
            .as_str()
            .is_none_or(|own| own.eq_ignore_ascii_case(currency));
        match top {
            Some(top) if salary["period"] == "year" && same_currency => {
                if top < floor {
                    return refuse(format!(
                        "Salary up to {top} {currency} a year is below the floor of {floor}"
                    ));
                }
            }
            // Another currency, period or an open range cannot be compared.
            _ => unchecked.push("salary"),
        }
    }
    let words = |text: &str| -> String {
        let words: Vec<String> = domain::casefold(text)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_owned)
            .collect();
        format!(" {} ", words.join(" "))
    };
    if let (Some(allowed), Some(location)) = (
        discovery["allowed_locations"]
            .as_array()
            .filter(|a| !a.is_empty()),
        job["location"].as_str().filter(|l| *l != "unknown"),
    ) && !allowed
        .iter()
        .filter_map(Value::as_str)
        .any(|place| words(location).contains(&words(place)))
    {
        return refuse(format!("Location {location} is not in allowed_locations"));
    }
    if let (Some(allowed), Some(arrangement)) = (
        discovery["allowed_work_arrangements"]
            .as_array()
            .filter(|a| !a.is_empty()),
        job["work_arrangement"].as_str().filter(|a| *a != "unknown"),
    ) && !allowed.iter().any(|a| a == arrangement)
    {
        return refuse(format!(
            "Work arrangement {arrangement} is not in allowed_work_arrangements"
        ));
    }
    if let (Some(max), Some(days)) = (
        discovery["max_office_days_per_week"].as_f64(),
        job["office_days_per_week"].as_f64(),
    ) && days > max
    {
        return refuse(format!(
            "{days} office days a week is over max_office_days_per_week ({max})"
        ));
    }
    let mut terms = json!({});
    for field in JOB_FIELDS {
        terms[field] = job[field].clone();
    }
    terms["unchecked"] = json!(unchecked);
    Ok(terms)
}

impl Engine {
    fn block_role_duplicate(&self, record: &str) -> Result<()> {
        if let Some(other) = self.role_duplicate(record)? {
            return Err(Error::new(
                "duplicate_blocked",
                format!(
                    "Same employer and role already progressed in applications/{other}; reconcile it first"
                ),
            ));
        }
        Ok(())
    }
    pub(super) fn daily_budget_snapshot(&self, state: &Value) -> Result<Value> {
        let settings = self.settings()?;
        let tz_name = s(&settings, "timezone")?;
        let zone: chrono_tz::Tz = tz_name
            .parse()
            .map_err(|_| Error::new("invalid_arguments", "Configure an IANA timezone"))?;
        let today = chrono::Utc::now().with_timezone(&zone).date_naive();
        let mut used: u64 = 0;
        let mut by_channel: BTreeMap<String, u64> = BTreeMap::new();
        for attempt in state["attempts"].as_object().unwrap().values() {
            let status = match SubmissionState::parse(&attempt["status"]) {
                Ok(st) => st,
                Err(_) => continue,
            };
            let Some(stamp) = attempt.get("began_at").and_then(Value::as_str) else {
                if matches!(
                    status,
                    SubmissionState::Reserved | SubmissionState::Cancelled
                ) {
                    continue;
                }
                continue;
            };
            if let Ok(began) = chrono::DateTime::parse_from_rfc3339(stamp)
                && began.with_timezone(&zone).date_naive() == today
            {
                used += 1;
                let ch = attempt
                    .get("channel")
                    .and_then(Value::as_str)
                    .unwrap_or("portal")
                    .to_owned();
                *by_channel.entry(ch).or_insert(0) += 1;
            }
        }
        let limit = settings
            .get("max_daily_submissions")
            .and_then(Value::as_u64);
        let remaining = limit.map(|l| l.saturating_sub(used));
        let mut channels = serde_json::Map::new();
        if let Some(ch_limits) = settings
            .get("daily_channel_limits")
            .and_then(Value::as_object)
        {
            for (ch, val) in ch_limits {
                if let Some(ch_limit) = val.as_u64() {
                    let ch_used = *by_channel.get(ch).unwrap_or(&0);
                    channels.insert(
                        ch.clone(),
                        json!({
                            "limit": ch_limit,
                            "used": ch_used,
                            "remaining": ch_limit.saturating_sub(ch_used)
                        }),
                    );
                }
            }
        }
        for (ch, ch_used) in by_channel {
            channels.entry(ch).or_insert_with(|| {
                json!({
                    "limit": Value::Null,
                    "used": ch_used,
                    "remaining": Value::Null
                })
            });
        }
        Ok(json!({
            "date": today.to_string(),
            "timezone": tz_name,
            "limit": limit,
            "used": used,
            "remaining": remaining,
            "channels": channels
        }))
    }

    pub(super) fn copy_artifact(&self, source: &str, folder: &str) -> Result<Value> {
        let path = self.artifact_path(source, &["pdf", "md", "txt", "json", "jpg", "png"])?;
        let bytes = fs::read(&path)?;
        if bytes.len() > 30_000_000 {
            return Err(Error::new("invalid_arguments", "Artifact exceeds 30 MB"));
        }
        let sha = domain::digest(&bytes);
        if workspace::imported_cv_sha256(source).is_some_and(|expected| expected != sha) {
            return Err(Error::new(
                "artifact_changed",
                "The saved CV changed while preparing application materials. Review and import the intended CV again.",
            ));
        }
        let ext = path
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        self.store_artifact(&bytes, &ext, folder, source)
    }
    /// Content-addressed and immutable: the same bytes always land at the same path.
    fn store_artifact(&self, bytes: &[u8], ext: &str, folder: &str, source: &str) -> Result<Value> {
        let sha = domain::digest(bytes);
        let rel = format!("applications/operations/{folder}/{sha}.{ext}");
        let target = self.safe_path(
            &rel,
            &["applications"],
            &["pdf", "md", "txt", "json", "jpg", "png"],
        )?;
        if target.exists() && fs::read(&target)? != bytes {
            return Err(Error::new(
                "artifact_changed",
                "Immutable artifact hash mismatch",
            ));
        }
        if !target.exists() {
            storage::atomic_write(&target, bytes)?;
        }
        Ok(json!({"path":rel,"sha256":sha,"original_path":source}))
    }
    /// For an agent without file access: save supplied bytes (a job ad, answers, a
    /// screenshot) where the path-taking tools can use them. Nothing is overwritten.
    pub(super) fn save_artifact(&self, args: &Value) -> Result<Value> {
        use base64::Engine as _;
        let name = s(args, "name")?;
        let ext = Path::new(name)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !["pdf", "md", "txt", "json", "jpg", "png"].contains(&ext.as_str()) {
            return Err(Error::new(
                "invalid_arguments",
                "Name the file .pdf, .md, .txt, .json, .jpg or .png",
            ));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s(args, "content_base64")?)
            .map_err(|_| Error::new("invalid_arguments", "content_base64 is not base64"))?;
        if bytes.len() > 5_000_000 {
            return Err(Error::new("invalid_arguments", "Artifact exceeds 5 MB"));
        }
        self.store_artifact(&bytes, &ext, "uploads", name)
    }
    /// The bytes of a saved artifact, such as a frozen CV to upload, for an agent without file access.
    pub(super) fn read_artifact(&self, rel: &str) -> Result<Value> {
        use base64::Engine as _;
        let bytes =
            fs::read(self.artifact_path(rel, &["pdf", "md", "txt", "json", "jpg", "png"])?)?;
        if bytes.len() > 10_000_000 {
            return Err(Error::new("invalid_arguments", "Artifact exceeds 10 MB"));
        }
        Ok(
            json!({"path":rel,"sha256":domain::digest(&bytes),"content_base64":base64::engine::general_purpose::STANDARD.encode(&bytes)}),
        )
    }
    pub(super) fn prepare_packet(&self, args: &Value, state: &Value) -> Result<Value> {
        let run = self.active_run(state, s(args, "run_id")?)?;
        if run["operation"] != "apply" {
            return Err(Error::new(
                "invalid_state",
                "Submission packets require an apply run",
            ));
        }
        let record = s(args, "record")?;
        self.record_path(record, true)?;
        self.check_scope(&run, args)?;
        let company = s(args, "company")?;
        let vacancy_url = s(args, "vacancy_url")?;
        let duplicate = self.duplicate(
            state,
            company,
            vacancy_url,
            args.get("posting_id").and_then(Value::as_str),
            None,
        )?;
        let bound=duplicate["exact_matches"].as_array().unwrap().iter().find(|r|r["record"].as_str()==Path::new(record).file_name().and_then(|x|x.to_str())).ok_or_else(||Error::new("invalid_state","Packet vacancy identity does not match its canonical record; record the identity first"))?;
        let employer = bound
            .get("company")
            .and_then(Value::as_str)
            .unwrap_or_else(|| {
                Regex::new(r"\s+[—–-]\s+")
                    .unwrap()
                    .split(bound["title"].as_str().unwrap_or_default())
                    .next()
                    .unwrap_or_default()
            });
        if domain::company_key(company) != domain::company_key(employer) {
            return Err(Error::new(
                "invalid_state",
                "Packet company does not match its canonical record",
            ));
        }
        if duplicate["blocked"] == true {
            return Err(Error::new(
                "duplicate_blocked",
                "Duplicate or uncertain prior submission; reconcile it first",
            ));
        }
        self.block_role_duplicate(record)?;
        let settings = self.settings()?;
        check_filters(&settings, args)?;
        let job = check_job_terms(&settings, args.get("job"))?;
        if Path::new(s(args, "cv_path")?)
            .extension()
            .and_then(|x| x.to_str())
            .is_none_or(|ext| !ext.eq_ignore_ascii_case("pdf"))
            || !["md", "txt", "json"].contains(
                &Path::new(s(args, "answers_path")?)
                    .extension()
                    .and_then(|x| x.to_str())
                    .unwrap_or_default(),
            )
        {
            return Err(Error::new(
                "invalid_arguments",
                "Packet needs a PDF and an exact answer/message file",
            ));
        }
        // The job ad is frozen with the packet so it can be read after the
        // posting closes. Skipping it must be an explicit, recorded choice.
        let vacancy = match (
            args.get("vacancy_text_path").and_then(Value::as_str),
            args.get("vacancy_text_unavailable").and_then(Value::as_str),
        ) {
            (Some(path), None) => {
                if !["md", "txt"].contains(
                    &Path::new(path)
                        .extension()
                        .and_then(|x| x.to_str())
                        .unwrap_or_default(),
                ) || fs::read(self.artifact_path(path, &["md", "txt"])?)?.len() < 200
                {
                    return Err(Error::new(
                        "invalid_arguments",
                        "Save the full job ad as a .md or .txt file of at least 200 bytes",
                    ));
                }
                Some(path)
            }
            (None, Some(_)) => None,
            _ => {
                return Err(Error::new(
                    "invalid_arguments",
                    "Save the full job ad and pass vacancy_text_path, or pass vacancy_text_unavailable with the reason it cannot be captured",
                ));
            }
        };
        let mut source_hashes = serde_json::Map::new();
        for source in settings["answer_sources"].as_array().unwrap() {
            let source = source.as_str().unwrap();
            source_hashes.insert(
                source.into(),
                json!(domain::digest(&fs::read(self.text_path(source)?)?)),
            );
        }
        let mut packet = json!({"record":record,"company":company,"vacancy_url":domain::normal_url(vacancy_url)?,"source":args["source"],"posting_id":args.get("posting_id").cloned().unwrap_or(Value::Null),"cv":self.copy_artifact(s(args,"cv_path")?,"packets")?,"answers":self.copy_artifact(s(args,"answers_path")?,"packets")?,"source_record":self.copy_artifact(record,"packets")?,"answer_source_sha256":source_hashes,"ledger_revision":self.revision(),"ledger_dirty":self.dirty()});
        if let Some(ch) = args.get("channel").and_then(Value::as_str) {
            packet["channel"] = json!(ch);
        }
        packet["job"] = job;
        match vacancy {
            Some(path) => packet["vacancy"] = self.copy_artifact(path, "packets")?,
            None => packet["vacancy_unavailable"] = args["vacancy_text_unavailable"].clone(),
        }
        let id = domain::digest(&domain::encoded(&packet)?);
        storage::atomic_write(
            &self
                .root
                .join(format!("applications/operations/packets/{id}.json")),
            &domain::encoded(&packet)?,
        )?;
        Ok(json!({"run_id":args["run_id"],"packet_id":id,"packet":packet}))
    }
    pub(super) fn check_scope(&self, run: &Value, packet: &Value) -> Result<()> {
        if let Some(record) = run["scope"].get("record")
            && record != &packet["record"]
        {
            return Err(Error::new(
                "invalid_state",
                "Packet record outside this run",
            ));
        }
        if let Some(company) = run["scope"].get("company").and_then(Value::as_str)
            && domain::company_key(company) != domain::company_key(s(packet, "company")?)
        {
            return Err(Error::new(
                "invalid_state",
                "Packet company outside this run",
            ));
        }
        if !run["scope"]["sources"]
            .as_array()
            .is_some_and(|a| a.contains(&packet["source"]))
        {
            return Err(Error::new(
                "invalid_state",
                "Packet source outside this run",
            ));
        }
        Ok(())
    }
    pub(super) fn packet(&self, id: &str) -> Result<Value> {
        if id.len() != 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::new("invalid_arguments", "Invalid packet ID"));
        }
        let path = self.safe_path(
            &format!("applications/operations/packets/{id}.json"),
            &["applications"],
            &["json"],
        )?;
        let packet: Value = serde_json::from_slice(&fs::read(path)?)?;
        if domain::digest(&domain::encoded(&packet)?) != id {
            return Err(Error::new(
                "artifact_changed",
                "Packet was changed after preparation",
            ));
        }
        for field in ["cv", "answers", "source_record", "vacancy"] {
            if field == "vacancy" && packet.get(field).is_none() {
                continue; // packets from before job ads were frozen, or an explicit reason
            }
            let item = &packet[field];
            let path = self.safe_path(
                s(item, "path")?,
                ARTIFACT_ROOTS,
                &["pdf", "md", "txt", "json"],
            )?;
            if json!(domain::digest(&fs::read(path)?)) != item["sha256"] {
                return Err(Error::new(
                    "artifact_changed",
                    "Submitted artifact was changed after preparation",
                ));
            }
        }
        Ok(packet)
    }
    pub(super) fn validate_answer_sources(&self, packet: &Value, code: &str) -> Result<()> {
        self.validate_answer_sources_with_settings(packet, code, &self.settings()?)
    }
    fn validate_answer_sources_with_settings(
        &self,
        packet: &Value,
        code: &str,
        settings: &Value,
    ) -> Result<()> {
        let sources = settings["answer_sources"].as_array().unwrap();
        let hashes = packet["answer_source_sha256"]
            .as_object()
            .ok_or_else(|| Error::new("artifact_changed", "Packet lacks answer source hashes"))?;
        if sources.len() != hashes.len()
            || sources
                .iter()
                .any(|s| !hashes.contains_key(s.as_str().unwrap_or_default()))
        {
            return Err(Error::new(
                code,
                "Canonical answers changed; prepare a new packet after cancelling only an unstarted reservation",
            ));
        }
        for source in sources {
            let path = source.as_str().unwrap();
            if json!(domain::digest(&fs::read(self.text_path(path)?)?)) != hashes[path] {
                return Err(Error::new(
                    code,
                    "Canonical answers changed; prepare a new packet after cancelling only an unstarted reservation",
                ));
            }
        }
        Ok(())
    }
    pub(super) fn reserve(&self, args: &Value, state: &mut Value) -> Result<Value> {
        let id = s(args, "run_id")?;
        let run = self.active_run(state, id)?;
        let packet = self.packet(s(args, "packet_id")?)?;
        if run["operation"] != "apply"
            || run["scope"]
                .get("dry_run")
                .and_then(Value::as_bool)
                .unwrap_or(true)
        {
            return Err(Error::new(
                "invalid_state",
                "Dry runs cannot reserve a real submission. A run without scope.dry_run=false is a dry run: finish this run, then start an apply run with scope.dry_run=false only when submitting is authorised",
            ));
        }
        self.check_scope(&run, &packet)?;
        let attempts: Vec<_> = state["attempts"]
            .as_object()
            .unwrap()
            .values()
            .filter(|a| a["run_id"] == id)
            .collect();
        let cap = run["scope"]["max_submissions"].as_u64().unwrap_or(0);
        if attempts.len() as u64
            >= run["scope"]
                .get("max_attempts")
                .and_then(Value::as_u64)
                .unwrap_or(cap * 3)
        {
            return Err(Error::new(
                "cap_reached",
                "Total attempt cap reached, including negative/cancelled attempts",
            ));
        }
        if attempts
            .iter()
            .filter(|a| a["status"] != "cancelled")
            .count() as u64
            >= cap
        {
            return Err(Error::new("cap_reached", "Submission cap reached"));
        }
        if self.duplicate(
            state,
            s(&packet, "company")?,
            s(&packet, "vacancy_url")?,
            packet.get("posting_id").and_then(Value::as_str),
            None,
        )?["blocked"]
            == true
        {
            return Err(Error::new(
                "duplicate_blocked",
                "Submission already reserved, submitted or uncertain",
            ));
        }
        self.block_role_duplicate(s(&packet, "record")?)?;
        let settings = self.settings()?;
        check_filters(&settings, &packet)?;
        check_job_terms(&settings, packet.get("job"))?;
        let attempt_id = uuid::Uuid::new_v4().to_string();
        let mut attempt = packet;
        attempt["id"] = json!(attempt_id);
        attempt["run_id"] = json!(id);
        attempt["packet_id"] = args["packet_id"].clone();
        attempt["status"] = json!(SubmissionState::Reserved);
        attempt["reserved_at"] = json!(domain::now());
        state["attempts"][&attempt_id] = attempt.clone();
        Ok(json!({"run_id":id,"attempt":attempt}))
    }
    pub(super) fn begin(&self, args: &Value, state: &mut Value) -> Result<Value> {
        let id = s(args, "attempt_id")?;
        let attempt = state["attempts"].get(id).cloned().ok_or_else(|| {
            Error::new(
                "submit_replay_blocked",
                "Only a reserved attempt can begin; never repeat a submitting/unknown attempt",
            )
        })?;
        if SubmissionState::parse(&attempt["status"])? != SubmissionState::Reserved {
            return Err(Error::new(
                "submit_replay_blocked",
                "Only a reserved attempt can begin; never repeat a submitting/unknown attempt",
            ));
        }
        self.active_run(state, s(&attempt, "run_id")?)?;
        let packet = self.packet(s(&attempt, "packet_id")?)?;
        let settings = self.settings()?;
        self.validate_answer_sources_with_settings(&packet, "answers_changed", &settings)?;
        if self.duplicate(
            state,
            s(&packet, "company")?,
            s(&packet, "vacancy_url")?,
            packet.get("posting_id").and_then(Value::as_str),
            Some(id),
        )?["blocked"]
            == true
        {
            return Err(Error::new(
                "duplicate_blocked",
                "A later ledger update now blocks submission",
            ));
        }
        self.block_role_duplicate(s(&packet, "record")?)?;
        check_filters(&settings, &packet)?;
        check_job_terms(&settings, packet.get("job"))?;
        // Engine::call holds the exclusive workspace lock through the check and commit.
        let began = chrono::Utc::now();
        // Never assume portal: an email must not take a portal permit or cap.
        let channel = packet.get("channel").and_then(Value::as_str).ok_or_else(|| {
            Error::new(
                "invalid_state",
                "This packet records no channel; cancel the reservation and prepare a new packet with channel",
            )
        })?;
        match channel {
            "portal" => require_permission(&settings, "auto_apply_portal", "A portal submission")?,
            _ => require_permission(
                &settings,
                "auto_send_first_contact_email",
                "Sending a first-contact application email",
            )?,
        }
        let total_limit = settings["max_daily_submissions"].as_u64();
        let channel_limit = settings
            .get("daily_channel_limits")
            .and_then(|m| m.get(channel))
            .and_then(Value::as_u64);
        if total_limit.is_some() || channel_limit.is_some() {
            let zone = s(&settings, "timezone")?
                .parse::<chrono_tz::Tz>()
                .map_err(|_| Error::new("invalid_arguments", "Configure an IANA timezone"))?;
            check_daily_submission_budget(
                state,
                total_limit.unwrap_or(u64::MAX),
                channel_limit.map(|cl| (channel, cl)),
                zone,
                began,
            )?;
        }
        state["attempts"][id]["status"] = json!(SubmissionState::Submitting);
        state["attempts"][id]["began_at"] =
            json!(began.to_rfc3339_opts(chrono::SecondsFormat::Micros, false));
        Ok(
            json!({"run_id":attempt["run_id"],"attempt_id":id,"status":"submitting","ready_for_single_submit":true,"packet":packet}),
        )
    }
    pub(super) fn finish_submission(
        &self,
        args: &Value,
        state: &mut Value,
        changes: &mut Vec<Value>,
    ) -> Result<Value> {
        let id = s(args, "attempt_id")?;
        let attempt = state["attempts"].get(id).cloned().ok_or_else(|| {
            Error::new(
                "invalid_state",
                "Only submitting/unknown attempts can be resolved",
            )
        })?;
        if !SubmissionState::parse(&attempt["status"])?.may_resolve() {
            return Err(Error::new(
                "invalid_state",
                "Only submitting/unknown attempts can be resolved",
            ));
        }
        self.evidence(&args["evidence"])?;
        let outcome = s(args, "outcome")?;
        if ["submitted", "not_submitted"].contains(&outcome)
            && args["evidence"].as_array().unwrap().is_empty()
        {
            return Err(Error::new(
                "invalid_arguments",
                "Confirmed or negative submission resolution needs evidence, not elapsed time",
            ));
        }
        let record = s(&attempt, "record")?;
        let current=pipeline::build(&self.root)?.records.into_iter().find(|r|r["record"].as_str()==Path::new(record).file_name().and_then(|x|x.to_str())).ok_or_else(||Error::new("missing_resource",format!("Missing canonical record {record}; restore or reconcile this exact linked record before resolving the attempt")))?;
        let receipt = args
            .get("receipt_path")
            .and_then(Value::as_str)
            .map(|p| self.copy_artifact(p, "receipts"))
            .transpose()?;
        let stage = match outcome {
            "submitted" => "applied",
            "outcome_unknown" => "needs-review",
            "not_submitted" => "prepared",
            _ => {
                return Err(Error::new(
                    "invalid_arguments",
                    "Unknown submission outcome",
                ));
            }
        };
        let mut tracking = json!({"stage":stage,"checked":self.today()?,"status_detail":args["summary"],"next_action":match outcome{"submitted"=>"Monitor for employer response","outcome_unknown"=>"Resolve submission outcome before retrying",_=>"Prepare a new verified attempt"},"company":attempt["company"],"vacancy_url":attempt["vacancy_url"],"posting_id":attempt["posting_id"],"source":attempt["source"],"record_evidence":format!("operations/packets/{}.json",s(&attempt,"packet_id")?)});
        let ladder = &domain::STAGES[..8];
        let stronger = current["stage"] == "closed"
            || ladder
                .iter()
                .position(|s| current["stage"] == *s)
                .is_some_and(|index| index > ladder.iter().position(|s| *s == stage).unwrap_or(1));
        if stronger {
            for field in ["stage", "next_action", "status_detail"] {
                if let Some(v) = current.get(field) {
                    tracking[field] = v.clone();
                }
            }
        }
        let mut links = vec![json!(format!(
            "applications/operations/packets/{}.json",
            s(&attempt, "packet_id")?
        ))];
        links.extend(args["evidence"].as_array().unwrap().clone());
        if let Some(r) = &receipt {
            links.push(r["path"].clone());
        }
        self.set_tracking(
            tracking::TrackingUpdate {
                record,
                tracking: &tracking,
                summary: s(args, "summary")?,
                evidence: &json!(links),
                key: s(args, "idempotency_key")?,
                correction: None,
                expected_record_sha256: None,
            },
            changes,
        )?;
        let updated = &mut state["attempts"][id];
        updated["status"] = json!(if outcome == "not_submitted" {
            "cancelled"
        } else {
            outcome
        });
        updated["resolved_at"] = json!(domain::now());
        updated["summary"] = args["summary"].clone();
        updated["evidence"] = args["evidence"].clone();
        updated["receipt"] = receipt.unwrap_or(Value::Null);
        Ok(
            json!({"run_id":attempt["run_id"],"attempt_id":id,"status":updated["status"],"record":record,"evidence":links}),
        )
    }
    pub(super) fn cancel(&self, args: &Value, state: &mut Value) -> Result<Value> {
        let id = s(args, "attempt_id")?;
        let attempt = state["attempts"].get_mut(id).ok_or_else(|| {
            Error::new(
                "invalid_state",
                "Only an unstarted reservation can be cancelled without outcome evidence",
            )
        })?;
        if SubmissionState::parse(&attempt["status"])? != SubmissionState::Reserved {
            return Err(Error::new(
                "invalid_state",
                "Only an unstarted reservation can be cancelled without outcome evidence",
            ));
        }
        attempt["status"] = json!(SubmissionState::Cancelled);
        attempt["summary"] = args["summary"].clone();
        attempt["resolved_at"] = json!(domain::now());
        Ok(
            json!({"run_id":attempt["run_id"],"attempt_id":id,"status":"cancelled","summary":args["summary"]}),
        )
    }
    pub(super) fn prepare_application(&self, args: &Value) -> Result<(Value, Vec<Value>)> {
        let key = s(args, "idempotency_key")?;
        let mut packet_args = args.clone();
        packet_args["idempotency_key"] = json!(format!("{key}:packet"));
        let p = self.call("prepare_packet", &packet_args);
        if p["ok"] != true {
            return Err(envelope_error(&p));
        }
        let a=self.call("reserve_submission",&json!({"run_id":args["run_id"],"packet_id":p["data"]["packet_id"],"idempotency_key":format!("{key}:reserve")}));
        if a["ok"] != true {
            return Err(envelope_error(&a));
        }
        let _guard = storage::WorkspaceLock::acquire(&self.root, false)?;
        let state = self.load_state()?;
        if state.get("pending").is_some() {
            return Err(Error::new(
                "pending_recovery",
                "Pending transaction: call rebuild_pipeline",
            ));
        }
        let attempt = &state["attempts"][a["data"]["attempt_id"].as_str().unwrap_or_default()];
        let active = state["runs"][s(args, "run_id")?]["status"] == "running";
        let status = &attempt["status"];
        let data = json!({"run_id":args["run_id"],"packet_id":p["data"]["packet_id"],"attempt_id":attempt["id"],"status":status,"packet":p["data"]["packet"]});
        let next = if status == "reserved" {
            json!({"tool":"begin_submission","arguments":{"attempt_id":attempt["id"],"idempotency_key":format!("{key}:begin")},"reason":"Only at the external submit boundary; verify current authority/form first."})
        } else if status == "cancelled" && active {
            let mut replacement = args.clone();
            replacement["idempotency_key"] = json!(format!(
                "replacement:{}",
                &domain::digest(&domain::encoded(
                    &json!({"key":key,"attempt_id":attempt["id"]})
                )?)[..32]
            ));
            json!({"tool":"prepare_application","arguments":replacement,"reason":"Only if the cancellation cause is resolved and this role is still in scope; otherwise stop. A new preparation still checks budget and duplicates."})
        } else {
            json!({"tool":"get_run","arguments":{"run_id":args["run_id"]},"reason":"This existing attempt has progressed; inspect it without repeating Submit."})
        };
        Ok((data, vec![next]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instant(stamp: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(stamp)
            .unwrap()
            .to_utc()
    }

    #[test]
    fn daily_submission_budget_rolls_over_at_local_midnight_on_a_dst_day() {
        // New York's spring-forward Sunday spans only 23 hours. These two
        // checks share a UTC date but fall on opposite sides of local midnight.
        let state = json!({"attempts":{"a":{"status":"submitted","began_at":"2026-03-08T00:00:00-05:00"}},"events":[]});
        let zone = chrono_tz::America::New_York;
        assert_eq!(
            check_daily_submission_budget(&state, 1, None, zone, instant("2026-03-09T03:59:59Z"))
                .unwrap_err()
                .code,
            "daily_submission_cap_reached"
        );
        check_daily_submission_budget(&state, 1, None, zone, instant("2026-03-09T04:00:00Z"))
            .unwrap();
    }

    #[test]
    fn daily_submission_budget_counts_begins_not_reservations_or_outcomes() {
        let state = json!({"attempts":{
            "reserved":{"status":"reserved"},
            "unstarted_cancellation":{"status":"cancelled"},
            "negative_resolution":{"status":"cancelled","began_at":"2026-03-08T11:00:00Z","evidence":["fixture"]},
            "submitting":{"status":"submitting","began_at":"2026-03-08T12:00:00Z"},
            "unknown":{"status":"outcome_unknown","began_at":"2026-03-08T13:00:00Z"},
            "submitted":{"status":"submitted","began_at":"2026-03-08T14:00:00Z"}
        }, "events":[]});
        let now = instant("2026-03-08T15:00:00Z");
        assert_eq!(
            check_daily_submission_budget(&state, 4, None, chrono_tz::UTC, now)
                .unwrap_err()
                .code,
            "daily_submission_cap_reached"
        );
        check_daily_submission_budget(&state, 5, None, chrono_tz::UTC, now).unwrap();
        assert_eq!(
            check_daily_submission_budget(
                &json!({"attempts":{},"events":[]}),
                0,
                None,
                chrono_tz::UTC,
                now
            )
            .unwrap_err()
            .code,
            "daily_submission_cap_reached"
        );
    }

    #[test]
    fn daily_channel_budget_enforces_portal_and_direct_email_separately() {
        let state = json!({"attempts":{
            "p1":{"status":"submitted","began_at":"2026-03-08T10:00:00Z"},
            "e1":{"status":"submitted","channel":"direct_email","began_at":"2026-03-08T11:00:00Z"}
        }, "events":[]});
        let now = instant("2026-03-08T15:00:00Z");
        assert_eq!(
            check_daily_submission_budget(
                &state,
                10,
                Some(("direct_email", 1)),
                chrono_tz::UTC,
                now
            )
            .unwrap_err()
            .code,
            "daily_channel_cap_reached"
        );
        check_daily_submission_budget(&state, 10, Some(("portal", 2)), chrono_tz::UTC, now)
            .unwrap();
    }
}
