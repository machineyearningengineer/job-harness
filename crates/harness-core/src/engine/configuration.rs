//! Focused workflow routing, settings and onboarding diagnostics.
use super::*;

impl Engine {
    pub(super) fn settings(&self) -> Result<Value> {
        let mut settings = json!({"schema_version":1,"timezone":"UTC","primary_cv":null,"preferred_browser":null,"answer_sources":["applications/approved-answers.md","context/profile/application-decisions.md"]});
        let path = self.text_path("config/career-ledger.json")?;
        if path.exists() {
            let supplied: Value = serde_json::from_slice(&fs::read(path)?)?;
            contracts::validate(contracts::ledger_schema(), &supplied)?;
            for (k, v) in supplied.as_object().expect("validated object") {
                settings[k] = v.clone();
            }
        }
        s(&settings, "timezone")?
            .parse::<chrono_tz::Tz>()
            .map_err(|_| Error::new("invalid_arguments", "Configure an IANA timezone"))?;
        if !settings["primary_cv"].is_null() {
            self.artifact_path(s(&settings, "primary_cv")?, &["pdf"])?;
        }
        if !settings["preferred_browser"].is_null() {
            s(&settings, "preferred_browser")?;
        }
        let sources = settings["answer_sources"]
            .as_array()
            .ok_or_else(|| Error::new("invalid_arguments", "Answer sources must be an array"))?;
        if sources.is_empty() || sources.len() > 20 {
            return Err(Error::new(
                "invalid_arguments",
                "Configure one to twenty canonical answer sources",
            ));
        }
        for source in sources {
            self.safe_path(
                source.as_str().ok_or_else(|| {
                    Error::new("invalid_arguments", "Answer source must be a text path")
                })?,
                &["context", "applications"],
                &["md"],
            )?;
        }
        Ok(settings)
    }
    pub(super) fn today(&self) -> Result<String> {
        let settings = self.settings()?;
        let tz = s(&settings, "timezone")?
            .parse::<chrono_tz::Tz>()
            .map_err(|_| Error::new("invalid_arguments", "Configure an IANA timezone"))?;
        Ok(chrono::Utc::now()
            .with_timezone(&tz)
            .date_naive()
            .to_string())
    }
    pub(super) fn operations(&self) -> Result<Value> {
        // The workspace file holds only overrides. A value equal to a past toolkit default
        // was copied by an older setup, not chosen, so the current default replaces it.
        let mut config: Value =
            serde_json::from_slice(include_bytes!("../../../../resources/workflows.json"))?;
        let past: Value =
            serde_json::from_slice(include_bytes!("../../../../resources/workflows-past.json"))?;
        let path = self.text_path("config/career-workflows.json")?;
        if path.exists() {
            let saved: Value = serde_json::from_slice(&fs::read(path)?)?;
            let chosen = |key: &str, value: &Value| {
                !past[key].as_array().is_some_and(|old| old.contains(value))
            };
            for (key, value) in saved.as_object().into_iter().flatten() {
                if key != "workflows" && chosen(key, value) {
                    config[key] = value.clone();
                }
            }
            for (name, spec) in saved["workflows"].as_object().into_iter().flatten() {
                let Some(fields) = spec.as_object() else {
                    config["workflows"][name] = spec.clone();
                    continue;
                };
                for (field, value) in fields {
                    if chosen(&format!("{name}.{field}"), value) {
                        config["workflows"][name][field] = value.clone();
                    }
                }
            }
        }
        contracts::validate(contracts::workflow_schema(), &config)?;
        if config["schema_version"] != 1
            || !config["shared_reads"].is_array()
            || !config["workflows"].is_object()
        {
            return Err(Error::new(
                "invalid_arguments",
                "Invalid workflow configuration",
            ));
        }
        for operation in [
            "review_inbox",
            "tidy_inbox",
            "discover",
            "apply",
            "schedule",
            "prepare_interview",
            "update_knowledge",
            "reconcile",
        ] {
            s(&config["workflows"][operation], "skill")?;
            s(&config["workflows"][operation], "result")?;
        }
        Ok(config)
    }
    pub(super) fn plan(&self, operation: &str, scope: Value) -> Result<Value> {
        let operations = self.operations()?;
        let workflow = operations["workflows"]
            .get(operation)
            .ok_or_else(|| Error::new("invalid_arguments", "Unknown workflow"))?;
        let mut reads = operations["shared_reads"].as_array().unwrap().clone();
        for path in self.settings()?["answer_sources"].as_array().unwrap() {
            if !reads.contains(path) {
                reads.push(path.clone());
            }
        }
        Ok(
            json!({"operation":operation,"scope":scope,"skill":workflow["skill"],"result":workflow["result"],"shared_reads":reads,"settings":self.settings()?,"ledger":self.root,"authority":"User request controls scope. A plan or run is not external-action permission."}),
        )
    }
    pub(super) fn bootstrap(&self, args: &Value, state: &Value) -> Result<Value> {
        let plan = args
            .get("operation")
            .and_then(Value::as_str)
            .map(|op| self.plan(op, args.get("scope").cloned().unwrap_or(json!({}))))
            .transpose()?;
        // Only reconcile works the unresolved rows; every other task gets their count.
        let rows = match args.get("operation").and_then(Value::as_str) {
            Some("reconcile") => json!({}),
            _ => json!({"limit":0}),
        };
        let health = self.compact("reconcile_tracker", self.reconcile(state)?, &rows, state)?;
        let supplied: BTreeSet<String> = args
            .get("capabilities")
            .map(string_array)
            .transpose()?
            .unwrap_or_default()
            .into_iter()
            .collect();
        let required = match args.get("operation").and_then(Value::as_str) {
            Some("review_inbox") => vec!["mail.search", "mail.read"],
            Some("tidy_inbox") => vec!["mail.search", "mail.read", "mail.modify"],
            Some("discover" | "prepare_interview") => vec!["web.read"],
            Some("apply") => vec![
                "web.read",
                "browser.form",
                "browser.upload",
                "browser.submit",
            ],
            Some("schedule") => vec!["mail.read", "calendar.read", "calendar.book"],
            _ => vec![],
        };
        let mut missing: Vec<&str> = required
            .into_iter()
            .filter(|s| !supplied.contains(*s))
            .collect();
        missing.sort_unstable();
        let settings = self.settings()?;
        let mut paths = string_array(&settings["answer_sources"])?;
        if let Some(plan) = &plan {
            paths.extend(string_array(&plan["shared_reads"])?);
            paths.push(s(plan, "skill")?.into());
        } else {
            paths.push("AGENTS.md".into());
        }
        let mut issues = vec![];
        let mut seen = BTreeSet::new();
        for path in paths {
            if !seen.insert(path.clone()) {
                continue;
            }
            let exists = self.text_path(&path).is_ok_and(|p| p.is_file())
                || workspace::resource_text(&path).is_some();
            if !exists {
                issues.push(json!({"code":"missing_source","path":path,"message":"Supply this canonical source before acting on its facts/instructions."}));
            }
        }
        if args["operation"] == "apply" {
            let cv = &settings["primary_cv"];
            if cv.as_str().is_none_or(|s| {
                self.artifact_path(s, &["pdf"])
                    .map_or(true, |p| !p.is_file())
            }) {
                issues.push(json!({"code":"missing_primary_cv","path":cv,"message":"Configure primary_cv and supply the approved PDF before preparing an application."}));
            }
        }
        let route = plan.map(|mut p| {
            p.as_object_mut().unwrap().retain(|k, _| {
                ["operation", "scope", "skill", "result", "shared_reads"].contains(&k.as_str())
            });
            p
        });
        let binary = self.cli_fallback.as_ref();
        let tz_name = s(&settings, "timezone")?;
        let tz = tz_name
            .parse::<chrono_tz::Tz>()
            .map_err(|_| Error::new("invalid_arguments", "Configure an IANA timezone"))?;
        let now_utc = chrono::Utc::now();
        let now_local = now_utc.with_timezone(&tz);
        let clock = json!({
            "utc": now_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "local": now_local.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
            "today_local": now_local.date_naive().to_string(),
            "timezone": tz_name
        });
        let daily_budget = self.daily_budget_snapshot(state)?;
        Ok(
            json!({"contract_version":"2.0","clock":clock,"daily_budget":daily_budget,"ledger":self.root,"settings":settings,"plan":route,"health":health,"available_capabilities":supplied,"missing_capabilities":missing,"configuration_issues":issues,"cli_fallback":binary.map(|p|json!({"command":p,"args":["--root",self.root.to_string_lossy(),"call"],"cwd":self.root})),"paths":{"toolkit":"embedded","contract":"docs/job-harness-contract.md","onboarding":"docs/job-harness-onboarding.md"}}),
        )
    }
    pub(super) fn bootstrap_next(
        &self,
        args: &Value,
        data: &Value,
        state: &Value,
    ) -> Result<Vec<Value>> {
        let mut steps = vec![];
        if data["health"]["pipeline_stale"] == true {
            steps.push(json!({"tool":"rebuild_pipeline","arguments":{"idempotency_key":format!("repair:{}",domain::digest(&domain::encoded(&json!(pipeline::build(&self.root)?.records))?))},"reason":"Regenerate stale local views."}));
        }
        for (id, run) in state["runs"].as_object().unwrap() {
            if let (true, Some(question)) = (
                run["status"] == "running",
                run["waiting"]["question"].as_str(),
            ) {
                steps.push(json!({"tool":"resume_run","arguments":{"run_id":id},"reason":format!("This run waits for the person: {question} Ask them now; pass their own answer as answer. If they drop it, finish_run instead.")}));
            }
        }
        steps.truncate(2);
        if args.get("operation").is_some() {
            steps.push(json!({"tool":"read_record","arguments":{"path":data["plan"]["skill"]},"reason":"Read the focused workflow."}));
            if let Some((id, _)) = state["runs"].as_object().unwrap().iter().find(|(_, run)| {
                run["status"] == "running"
                    && run["operation"] == args["operation"]
                    && run.get("checkpoint").is_some()
                    && args.get("scope").is_none_or(|scope| scope == &run["scope"])
            }) {
                steps.push(json!({"tool":"get_run","arguments":{"run_id":id},"reason":"Inspect saved work, current scope and unresolved actions. Continue only under a matching request."}));
            } else if args["operation"] == "apply" {
                let mut active = state["runs"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(_, r)| r["operation"] == "apply" && r["status"] == "running");
                if let (Some((id, _)), None) = (active.next(), active.next()) {
                    steps.push(json!({"tool":"get_run","arguments":{"run_id":id},"reason":"Check the active run's scope and attempts before starting another. Continue only if the user request matches."}));
                }
            }
            let issues = data["configuration_issues"].as_array().unwrap();
            let reads:Vec<_> = string_array(&data["plan"]["shared_reads"])?.into_iter()
                .filter(|path| !issues.iter().any(|issue|issue["code"]=="missing_source" && issue["path"]==*path))
                .take(20).enumerate().map(|(i,path)|json!({"id":format!("read{i}"),"tool":"read_record","arguments":{"path":path}})).collect();
            if !reads.is_empty() {
                steps.push(json!({"tool":"query_batch","arguments":{"steps":reads},"reason":"Read shared sources using these workspace-relative paths unchanged."}));
            }
        }
        Ok(steps)
    }
    pub(super) fn inspect_tools(&self, args: &Value) -> Result<Value> {
        if args["include_schemas"] == true && args.get("names").is_none() {
            return Err(Error::new(
                "invalid_arguments",
                "Request named tools when fetching schemas",
            ));
        }
        let specs = contracts::specs();
        let names = args
            .get("names")
            .map(string_array)
            .transpose()?
            .unwrap_or_else(|| specs.keys().cloned().collect());
        let mut rows = vec![];
        for name in names {
            let spec = specs
                .get(&name)
                .ok_or_else(|| Error::new("unknown_tool", "Unknown requested tool"))?;
            let mut row = json!({"name":name,"description":spec["description"],"read_only":spec["annotations"]["readOnlyHint"]});
            if args["include_schemas"] == true {
                row["inputSchema"] = spec["inputSchema"].clone();
                row["outputSchema"] = spec["outputSchema"].clone();
            }
            rows.push(row);
        }
        Ok(json!({"tools":rows}))
    }
}
