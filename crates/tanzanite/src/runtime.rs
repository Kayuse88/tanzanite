//! Runtime selection is shared by the CLI and the Host without linking the Host into the CLI.

use std::{env, fmt, str::FromStr};

use anyhow::{bail, Result};

/// The control plane responsible for running the application's workloads.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Runtime {
    /// Use the pinned Microsoft Developer Control Plane executable.
    #[default]
    Microsoft,
    /// Run the control plane inside the Host. No Microsoft DCP installation is used.
    Rust,
}

impl Runtime {
    /// An explicit CLI or environment choice takes priority over the Host's default.
    pub fn from_env() -> Result<Option<Self>> {
        match env::var("TANZANITE_RUNTIME") {
            Ok(value) => value.parse().map(Some),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(env::VarError::NotUnicode(_)) => {
                bail!("TANZANITE_RUNTIME must be rust or microsoft")
            }
        }
    }
}

impl FromStr for Runtime {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "rust" | "native" => Ok(Self::Rust),
            "microsoft" | "dcp" | "go" => Ok(Self::Microsoft),
            _ => bail!("invalid runtime, expected rust or microsoft (TANZANITE_RUNTIME)"),
        }
    }
}

impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Microsoft => "microsoft",
            Self::Rust => "rust",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_an_invalid_choice_never_falls_back() {
        assert_eq!(Runtime::default(), Runtime::Microsoft);
        for runtime in [Runtime::Rust, Runtime::Microsoft] {
            assert_eq!(runtime.to_string().parse::<Runtime>().unwrap(), runtime);
        }
        assert_eq!("native".parse::<Runtime>().unwrap(), Runtime::Rust);
        assert_eq!("go".parse::<Runtime>().unwrap(), Runtime::Microsoft);
        assert!("".parse::<Runtime>().is_err());
        assert!("auto".parse::<Runtime>().is_err());
    }
}
