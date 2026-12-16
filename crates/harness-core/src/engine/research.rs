//! Company observations are evidence for briefs, never candidate facts or job terms.
use super::*;
use chrono::NaiveDate;

fn research_path(args: &Value) -> Result<String> {
    let company = domain::company_key(s(args, "company")?);
    if company.is_empty() {
        return Err(Error::validation(
            "Supply a company name containing letters or digits",
        ));
    }
    let site = s(args, "company_site")?;
    domain::normal_url(site)?;
    let url = url::Url::parse(site).map_err(|_| Error::validation("Invalid company site"))?;
    let host = url
        .host_str()
        .ok_or_else(|| Error::validation("Missing company host"))?;
    let key = domain::digest(format!("{company}\n{host}").as_bytes());
    Ok(format!("context/companies/{key}.json"))
}

fn age_days(fact: &Value, today: NaiveDate) -> Result<i64> {
    let observed = s(fact, "observed_on")?;
    let date = observed
        .parse::<NaiveDate>()
        .map_err(|_| Error::validation("Use YYYY-MM-DD for observed_on"))?;
    if date.to_string() != observed || date > today {
        return Err(Error::validation(
            "Use an actual observation date through today in YYYY-MM-DD",
        ));
    }
    Ok((today - date).num_days())
}

impl Engine {
    fn research_today(&self) -> Result<NaiveDate> {
        self.today()?
            .parse()
            .map_err(|_| Error::new("invalid_state", "Invalid workspace date"))
    }

    pub(super) fn get_company_research(&self, args: &Value) -> Result<Value> {
        let rel = research_path(args)?;
        let path = self.journal_path(&rel)?;
        if !path.try_exists()? {
            return Ok(
                json!({"company":args["company"],"company_site":args["company_site"],"path":rel,"sha256":null,"facts":[]}),
            );
        }
        let invalid = || {
            Error::new(
                "invalid_state",
                "Malformed or mismatched company research. Inspect the original file.",
            )
        };
        let bytes = fs::read(&path)?;
        let mut doc: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if doc["schema_version"] != 1 || research_path(&doc).map_err(|_| invalid())? != rel {
            return Err(invalid());
        }
        let schema = &contracts::specs()["save_company_research"]["inputSchema"]["properties"];
        for field in ["company", "company_site", "facts"] {
            contracts::validate(&schema[field], &doc[field]).map_err(|_| invalid())?;
        }
        let today = self.research_today()?;
        let max_age = n(args, "max_age_days", 30) as i64;
        for fact in doc["facts"].as_array_mut().unwrap() {
            let age = age_days(fact, today).map_err(|_| invalid())?;
            fact["age_days"] = json!(age);
            fact["stale"] =
                json!(age > max_age || self.evidence(&json!([fact["source"]])).is_err());
        }
        Ok(
            json!({"company":doc["company"],"company_site":doc["company_site"],"path":rel,"sha256":domain::digest(&bytes),"facts":doc["facts"]}),
        )
    }

    pub(super) fn save_company_research(
        &self,
        args: &Value,
        state: &Value,
        changes: &mut Vec<Value>,
    ) -> Result<Value> {
        let run = s(args, "run_id")?;
        self.active_run(state, run)?;
        let rel = research_path(args)?;
        let path = self.journal_path(&rel)?;
        let current = if path.try_exists()? {
            json!(domain::digest(&fs::read(path)?))
        } else {
            Value::Null
        };
        if current != args["expected_sha256"] {
            return Err(Error::new(
                "stale_research",
                "Company research changed since last read",
            ));
        }
        let today = self.research_today()?;
        let facts = args["facts"].as_array().unwrap();
        for fact in facts {
            age_days(fact, today)?;
            if fact["source"] == rel {
                return Err(Error::validation(
                    "Cite the underlying source for company research",
                ));
            }
            self.evidence(&json!([fact["source"]]))?;
        }
        let doc = json!({"schema_version":1,"company":args["company"],"company_site":args["company_site"],"facts":facts});
        let bytes = storage::encoded(&doc);
        let sha = domain::digest(&bytes);
        let text = String::from_utf8(bytes).expect("JSON is UTF-8");
        changes.push(json!({"path":rel,"before_sha256":current,"text":text}));
        Ok(json!({"run_id":run,"path":rel,"sha256":sha,"fact_count":facts.len()}))
    }
}
