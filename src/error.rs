//! Error classification

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorClass {
    Ok,
    Timeout,
    Permission,
    Parse,
    SourceUnavailable,
    CommandFailed,
    VersionUnsupported,
    Io,
    Internal,
}

impl ErrorClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Timeout => "timeout",
            Self::Permission => "permission",
            Self::Parse => "parse",
            Self::SourceUnavailable => "source_unavailable",
            Self::CommandFailed => "command_failed",
            Self::VersionUnsupported => "version_unsupported",
            Self::Io => "io",
            Self::Internal => "internal",
        }
    }
}
