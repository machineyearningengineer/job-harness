//! Browser Relay is an optional host process. It never receives ledger settings.
use clap::{Args, ValueEnum};
use job_harness_core::HarnessError;
use std::{path::PathBuf, process::Command};

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub(crate) enum Action {
    Serve,
    View,
    Status,
    Mcp,
    Duplex,
}

#[derive(Args)]
pub(crate) struct Browser {
    #[arg(value_enum)]
    action: Action,
    /// Isolate the browser under this run ID. Omit for the desktop's jobs session.
    #[arg(long)]
    run_id: Option<String>,
    /// Browser host for view, status or MCP. For duplex, the remote agent host.
    #[arg(long)]
    ssh: Option<String>,
    #[arg(long, requires = "ssh")]
    identity: Option<PathBuf>,
    /// Explicit directory of files available for upload, on the browser host.
    #[arg(long)]
    uploads: Option<PathBuf>,
}
impl Browser {
    pub fn protocol(&self) -> bool {
        self.action == Action::Mcp
    }

    fn command(&self) -> anyhow::Result<Command> {
        let invalid = |s| HarnessError::new("invalid_arguments", s);
        let name = match &self.run_id {
            None => "jobs".into(),
            Some(id)
                if (1..=43).contains(&id.len())
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
            {
                format!("jobs-{id}")
            }
            _ => {
                return Err(invalid(
                    "Use a run ID of 1 to 43 letters, digits, underscores or hyphens.",
                )
                .into());
            }
        };
        if (self.action == Action::Serve && self.ssh.is_some())
            || (self.action == Action::Duplex && self.ssh.is_none())
            || (self.action != Action::Serve && self.uploads.is_some())
        {
            return Err(invalid("Run serve on the browser host. Only serve accepts --uploads. Duplex requires --ssh.").into());
        }
        let mut cmd = Command::new("browser-relay");
        cmd.arg(self.action.to_possible_value().unwrap().get_name())
            .args(["--session", &name]);
        if let Some(ssh) = &self.ssh {
            cmd.arg("--ssh").arg(ssh);
        }
        if let Some(identity) = &self.identity {
            cmd.arg("--identity").arg(identity);
        }
        if let Some(uploads) = &self.uploads {
            cmd.arg("--uploads").arg(uploads);
        }
        Ok(cmd)
    }
    pub fn run(self) -> anyhow::Result<()> {
        let mut cmd = self.command()?;
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let err = cmd.exec();
            Err(HarnessError::new(
                "missing_resource",
                format!("Could not launch browser-relay ({err}). Install Browser Relay on PATH."),
            )
            .into())
        }
        #[cfg(not(unix))]
        {
            let _ = &mut cmd;
            anyhow::bail!("Browser Relay requires macOS or Linux.")
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_browser_is_independent_of_ledger_and_agent() {
        let mut b = Browser {
            action: Action::Mcp,
            run_id: Some("batch-123".into()),
            ssh: Some("user@host".into()),
            identity: Some("a key".into()),
            uploads: None,
        };
        assert_eq!(
            b.command().unwrap().get_args().collect::<Vec<_>>(),
            [
                "mcp",
                "--session",
                "jobs-batch-123",
                "--ssh",
                "user@host",
                "--identity",
                "a key"
            ]
        );
        b.run_id = Some("../other".into());
        assert!(b.command().is_err());
        b.run_id = None;
        b.action = Action::Serve;
        assert!(b.command().is_err());
        b.ssh = None;
        b.identity = None;
        assert_eq!(b.command().unwrap().get_args().last().unwrap(), "jobs");
        b.action = Action::Duplex;
        assert!(b.command().is_err());
    }
}
