use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILURE: i32 = 1;
pub const EXIT_DIRTY_CHILD: i32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Text,
    Json,
}

impl FromStr for OutputFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "text" => Ok(OutputFormat::Text),
            "json" => Ok(OutputFormat::Json),
            other => Err(format!(
                "unsupported format '{other}' (expected text or json)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Severity::Error => write!(f, "error"),
            Severity::Warning => write!(f, "warning"),
            Severity::Info => write!(f, "info"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: String,
    pub severity: Severity,
    pub instance_path: String,
    pub message: String,
}

impl Diagnostic {
    pub fn error(
        code: impl Into<String>,
        instance_path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Error,
            instance_path: instance_path.into(),
            message: message.into(),
        }
    }

    pub fn warning(
        code: impl Into<String>,
        instance_path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Warning,
            instance_path: instance_path.into(),
            message: message.into(),
        }
    }

    pub fn info(
        code: impl Into<String>,
        instance_path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: Severity::Info,
            instance_path: instance_path.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandReport {
    pub ok: bool,
    pub command: String,
    pub summary: serde_json::Value,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone)]
pub struct CommandOutcome {
    pub exit_code: i32,
    pub report: CommandReport,
}

impl CommandOutcome {
    pub fn success(
        command: impl Into<String>,
        summary: serde_json::Value,
        diagnostics: Vec<Diagnostic>,
    ) -> Self {
        Self {
            exit_code: EXIT_OK,
            report: CommandReport {
                ok: true,
                command: command.into(),
                summary,
                diagnostics,
            },
        }
    }

    pub fn failure(
        exit_code: i32,
        command: impl Into<String>,
        summary: serde_json::Value,
        diagnostics: Vec<Diagnostic>,
    ) -> Self {
        Self {
            exit_code,
            report: CommandReport {
                ok: false,
                command: command.into(),
                summary,
                diagnostics,
            },
        }
    }

    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Json => {
                serde_json::to_string_pretty(&self.report).unwrap_or_else(|err| {
                    format!(r#"{{"ok":false,"command":"{}","summary":{{}},"diagnostics":[{{"code":"SERIALIZE_ERROR","severity":"error","instance_path":"","message":"{}"}}]}}"#, self.report.command, err)
                })
            }
            OutputFormat::Text => {
                let mut lines = Vec::new();
                let status = if self.report.ok { "ok" } else { "failed" };
                lines.push(format!("totem {}: {}", self.report.command, status));
                if let Some(map) = self.report.summary.as_object() {
                    for (k, v) in map {
                        lines.push(format!("  {k}: {v}"));
                    }
                }
                for diag in &self.report.diagnostics {
                    if diag.instance_path.is_empty() {
                        lines.push(format!(
                            "[{}] {}: {}",
                            diag.severity, diag.code, diag.message
                        ));
                    } else {
                        lines.push(format!(
                            "[{}] {} ({}): {}",
                            diag.severity, diag.code, diag.instance_path, diag.message
                        ));
                    }
                }
                lines.join("\n")
            }
        }
    }
}
