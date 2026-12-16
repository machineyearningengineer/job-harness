//! Bounded work intents and event history. Runs never grant external authority.
use super::*;

// Compare labels only. Keep the original scope intact for authorization checks.
fn comparable_scope(scope: &Value) -> Value {
    let mut key = scope.clone();
    let sources: BTreeSet<_> = scope["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| {
            if s.contains('/') || s.contains(':') {
                s.to_owned()
            } else {
                s.replace('_', " ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
            }
        })
        .collect();
    key["sources"] = json!(sources);
    if key["dry_run"] == false {
        key.as_object_mut().unwrap().remove("dry_run");
    }
    key
}

impl Engine {
    /// An unfinished run that is free to act: not waiting on the person.
    pub(super) fn active_run(&self, state: &Value, id: &str) -> Result<Value> {
        let run = self.open_run(state, id)?;
        if let Some(question) = run["waiting"]["question"].as_str() {
            return Err(Error::new(
                "invalid_state",
                format!(
                    "Run {id} waits for the person's decision: {question} Ask them, then call resume_run with their answer."
                ),
            ));
        }
        Ok(run)
    }
    fn open_run(&self, state: &Value, id: &str) -> Result<Value> {
        let run = state["runs"]
            .get(id)
            .ok_or_else(|| Error::new("invalid_state", "Unknown run"))?;
        if run["status"] != "running" {
            return Err(Error::new(
                "invalid_state",
                "Run is finished; start a new bounded run",
            ));
        }
        Ok(run.clone())
    }
    pub(super) fn start_run(&self, args: &Value, state: &mut Value) -> Result<Value> {
        let op = s(args, "operation")?;
        let scope = &args["scope"];
        self.plan(op, scope.clone())?;
        if op == "apply"
            && (scope["max_submissions"].as_u64().unwrap_or(0) == 0
                || scope["sources"].as_array().is_none_or(Vec::is_empty))
        {
            return Err(Error::new(
                "invalid_arguments",
                "Apply runs need scope.max_submissions >= 1 and non-empty scope.sources; add scope.dry_run=false only when submitting is authorised",
            ));
        }
        if op == "apply" {
            let key = comparable_scope(scope);
            for (id, run) in state["runs"].as_object().unwrap() {
                if run["operation"] == op
                    && run["status"] == "running"
                    && (scope["since"].as_str().is_some_and(|date| !date.is_empty())
                        || run["user_request"] == args["user_request"])
                    && comparable_scope(&run["scope"]) == key
                {
                    return Err(Error::new(
                        "invalid_state",
                        format!(
                            "Matching apply run {id} is active. Call get_run with run_id {id} and verify its scope and attempts before continuing."
                        ),
                    ));
                }
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let run = json!({"id":id,"operation":op,"scope":scope,"user_request":args["user_request"],"status":"running","started_at":domain::now(),"ledger_revision":self.revision(),"ledger_dirty":self.dirty(),"settings":self.settings()?});
        state["runs"][&id] = run.clone();
        Ok(json!({"run_id":id,"run":run}))
    }
    pub(super) fn checkpoint_run(&self, args: &Value, state: &mut Value) -> Result<Value> {
        let id = s(args, "run_id")?;
        let run = self.active_run(state, id)?;
        let revision = run["progress"]["revision"].as_u64().unwrap_or(0);
        if args["expected_revision"] != revision {
            return Err(Error::new(
                "stale_checkpoint",
                "Work changed. Read get_run and merge progress before saving.",
            ));
        }
        let checkpoint = &args["checkpoint"];
        let mut ids = BTreeSet::new();
        for field in ["completed", "remaining"] {
            for item in checkpoint[field].as_array().unwrap() {
                if !ids.insert(item.as_str().unwrap()) {
                    return Err(Error::new(
                        "invalid_arguments",
                        "Use each work ID once across completed and remaining",
                    ));
                }
            }
        }
        let mut sources = BTreeSet::new();
        for cursor in checkpoint["cursors"].as_array().unwrap() {
            if !sources.insert(s(cursor, "source")?) {
                return Err(Error::new(
                    "invalid_arguments",
                    "Supply one cursor per source",
                ));
            }
        }
        self.evidence(&checkpoint["evidence"])?;
        let progress = json!({"revision":revision+1,"updated_at":domain::now(),
            "completed_count":checkpoint["completed"].as_array().unwrap().len(),
            "remaining_count":checkpoint["remaining"].as_array().unwrap().len()});
        state["runs"][id]["progress"] = progress.clone();
        state["runs"][id]["checkpoint"] = checkpoint.clone();
        Ok(json!({"run_id":id,"progress":progress}))
    }
    pub(super) fn get_run(&self, args: &Value, state: &Value) -> Result<Value> {
        let id = s(args, "run_id")?;
        let run = state["runs"]
            .get(id)
            .ok_or_else(|| Error::new("invalid_state", "Unknown run"))?;
        let attempts: Vec<Value> = state["attempts"]
            .as_object()
            .unwrap()
            .values()
            .filter(|a| a["run_id"] == id)
            .cloned()
            .collect();
        // Inspect every action, including those beyond the requested page. A
        // checkpoint never decides whether an external action may be repeated.
        let mail: Vec<_> = pending_mail_actions(state)
            .into_iter()
            .filter(|row| row["run_id"] == id)
            .collect();
        let reconcile = attempts.iter().any(|attempt| {
            matches!(
                attempt["status"].as_str(),
                Some("submitting" | "outcome_unknown")
            )
        }) || mail.iter().any(|row| row["status"] != "queued");
        let resume_state = if reconcile {
            "reconcile"
        } else if run["status"] != "running" {
            "finished"
        } else if run.get("waiting").is_some() {
            "waiting"
        } else {
            "continue"
        };
        let archive_actions: Vec<_> = mail
            .iter()
            .take(100)
            .map(daily::public_archive_row)
            .collect();
        Ok(
            json!({"run":run,"attempts":attempts,"archive_actions":archive_actions,"resume_state":resume_state}),
        )
    }
    pub(super) fn events(&self, args: &Value, state: &Value) -> Result<Value> {
        let rows: Vec<Value> = state["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                (args.get("idempotency_key").is_none()
                    || args["idempotency_key"] == e["idempotency_key"])
                    && (args.get("run_id").is_none()
                        || args["run_id"] == e["run_id"]
                        || args["run_id"] == e["result"]["run_id"])
            })
            .cloned()
            .collect();
        let offset = n(args, "offset", 0);
        let limit = n(args, "limit", 10);
        Ok(
            json!({"events":rows.iter().rev().skip(offset).take(limit).collect::<Vec<_>>(),"total_matches":rows.len()}),
        )
    }
    /// Park a run on a question for the person. Its reservations stay; nothing can begin until resume_run.
    pub(super) fn pause_run(&self, args: &Value, state: &mut Value) -> Result<Value> {
        let id = s(args, "run_id")?;
        self.active_run(state, id)?;
        if state["attempts"].as_object().unwrap().values().any(|a| {
            a["run_id"] == id
                && SubmissionState::parse(&a["status"])
                    .is_ok_and(|status| status.unresolved() && status != SubmissionState::Reserved)
        }) {
            return Err(Error::new(
                "invalid_state",
                "A submission in this run has begun; record its outcome with finish_submission before pausing",
            ));
        }
        let waiting = json!({"question":s(args, "question")?,"options":args.get("options").cloned().unwrap_or(json!([])),"context":s(args, "context")?,"asked_at":domain::now()});
        state["runs"][id]["waiting"] = waiting.clone();
        Ok(json!({"run_id":id,"waiting":waiting}))
    }
    pub(super) fn resume_run(&self, args: &Value, state: &mut Value) -> Result<Value> {
        let id = s(args, "run_id")?;
        let mut decision = self.open_run(state, id)?["waiting"].clone();
        if decision.is_null() {
            return Err(Error::new(
                "invalid_state",
                "Run is not waiting for a decision",
            ));
        }
        decision["answer"] = json!(s(args, "answer")?);
        decision["answered_at"] = json!(domain::now());
        let run = state["runs"][id].as_object_mut().unwrap();
        run.remove("waiting");
        run.entry("decisions")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| Error::new("invalid_state", "Run decisions must be a list"))?
            .push(decision.clone());
        Ok(json!({"run_id":id,"decision":decision}))
    }
    pub(super) fn finish_run(&self, args: &Value, state: &mut Value) -> Result<Value> {
        let id = s(args, "run_id")?;
        let run = self.open_run(state, id)?;
        if args["status"] == "completed"
            && run["checkpoint"]["remaining"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        {
            return Err(Error::new(
                "invalid_state",
                "Work remains in the checkpoint. Update it or finish as partial.",
            ));
        }
        self.evidence(&args["evidence"])?;
        let active = state["attempts"].as_object().unwrap().values().any(|a| {
            a["run_id"] == id
                && SubmissionState::parse(&a["status"]).is_ok_and(SubmissionState::unresolved)
        });
        let unresolved_mail = pending_mail_actions(state)
            .iter()
            .any(|row| row["run_id"] == id && row["status"] != "queued");
        if args["status"] == "completed" && (active || unresolved_mail) {
            return Err(Error::new(
                "invalid_state",
                "Cannot complete a run with unresolved external action attempts",
            ));
        }
        for key in ["status", "summary", "evidence"] {
            state["runs"][id][key] = args[key].clone();
        }
        state["runs"][id]["finished_at"] = json!(domain::now());
        Ok(
            json!({"run_id":id,"status":args["status"],"summary":args["summary"],"evidence":args["evidence"]}),
        )
    }
}
