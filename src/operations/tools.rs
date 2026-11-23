//! External command-line tools (`ffmpeg`, `mkvmerge`): locating and probing them.
//!
//! Each tool runs from `PATH` by default. Setting `FFMPEG_PATH` or `MKVMERGE_PATH`
//! (for example in `.env`) points the app at a specific executable instead.

use std::env;
use std::ffi::{OsStr, OsString};
use std::process::Stdio;

use super::background_command;

/// An external program the app shells out to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternalTool {
    /// `ffmpeg`, used by the MKV -> MP4 tab.
    Ffmpeg,
    /// `mkvmerge` from MKVToolNix, used by the MKV Muxer tab.
    Mkvmerge,
}

impl ExternalTool {
    /// Every tool, for startup checks.
    pub const ALL: [Self; 2] = [Self::Ffmpeg, Self::Mkvmerge];

    /// Executable name looked up on `PATH`.
    pub fn default_program(self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::Mkvmerge => "mkvmerge",
        }
    }

    /// Environment variable that overrides the executable path.
    pub fn env_var(self) -> &'static str {
        match self {
            Self::Ffmpeg => "FFMPEG_PATH",
            Self::Mkvmerge => "MKVMERGE_PATH",
        }
    }

    /// Where to get the tool, for user-facing messages.
    pub fn install_hint(self) -> &'static str {
        match self {
            Self::Ffmpeg => "Install ffmpeg (https://ffmpeg.org)",
            Self::Mkvmerge => "Install MKVToolNix (https://mkvtoolnix.download)",
        }
    }

    /// Argument that makes the tool print its version and exit successfully.
    fn version_arg(self) -> &'static str {
        match self {
            Self::Ffmpeg => "-version",
            Self::Mkvmerge => "--version",
        }
    }

    /// The program to run: the override from [`Self::env_var`] if set, else the default name.
    pub fn program(self) -> OsString {
        program_from(env::var_os(self.env_var()), self.default_program())
    }

    /// Whether the tool can be started (runs it once with its version flag).
    ///
    /// This spawns a process, so call it off the UI thread.
    pub fn is_available(self) -> bool {
        probe(&self.program(), self.version_arg())
    }
}

/// Pick the override when it is set and non-empty, otherwise `default`.
fn program_from(override_value: Option<OsString>, default: &str) -> OsString {
    override_value
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.into())
}

/// Whether `program arg` starts and exits successfully.
fn probe(program: &OsStr, arg: &str) -> bool {
    background_command(program)
        .arg(arg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_wins_unless_empty() {
        assert_eq!(
            program_from(Some("C:/tools/ffmpeg.exe".into()), "ffmpeg"),
            "C:/tools/ffmpeg.exe"
        );
        assert_eq!(program_from(Some(OsString::new()), "ffmpeg"), "ffmpeg");
        assert_eq!(program_from(None, "ffmpeg"), "ffmpeg");
    }

    #[test]
    fn missing_program_is_reported_unavailable() {
        assert!(!probe(
            OsStr::new("definitely-not-a-real-tool-4f2a9c"),
            "--version"
        ));
    }

    #[test]
    fn each_tool_has_distinct_env_var() {
        assert_ne!(
            ExternalTool::Ffmpeg.env_var(),
            ExternalTool::Mkvmerge.env_var()
        );
    }
}
