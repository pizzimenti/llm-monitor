use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    User,
    Auto,
    Privileged,
}

impl RunMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "auto" => Some(Self::Auto),
            "privileged" => Some(Self::Privileged),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Auto => "auto",
            Self::Privileged => "privileged",
        }
    }
}

impl fmt::Display for RunMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequireMetrics {
    Core,
    Gpu,
    Full,
}

impl RequireMetrics {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "core" => Some(Self::Core),
            "gpu" => Some(Self::Gpu),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Gpu => "gpu",
            Self::Full => "full",
        }
    }
}

impl fmt::Display for RequireMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscalationBackend {
    None,
    Sudo,
    Systemd,
}

impl EscalationBackend {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "sudo" => Some(Self::Sudo),
            "systemd" => Some(Self::Systemd),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Sudo => "sudo",
            Self::Systemd => "systemd",
        }
    }
}

impl fmt::Display for EscalationBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
