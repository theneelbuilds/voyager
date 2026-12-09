use std::path::PathBuf;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxKind {
    None,
    Seatbelt,
    Bubblewrap,
}
pub struct Sandbox {
    pub kind: SandboxKind,
    pub available: bool,
}
impl Sandbox {
    pub fn detect() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self {
                kind: SandboxKind::Seatbelt,
                available: std::process::Command::new("sandbox-exec")
                    .arg("-V")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false),
            }
        }
        #[cfg(target_os = "linux")]
        {
            Self {
                kind: SandboxKind::Bubblewrap,
                available: std::process::Command::new("bwrap")
                    .arg("--version")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false),
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Self {
                kind: SandboxKind::None,
                available: false,
            }
        }
    }
    pub fn fail_closed_if_required(&self, required: bool) -> Result<(), String> {
        if required && !self.available {
            Err("sandbox required but unavailable".into())
        } else {
            Ok(())
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detect_runs() {
        let _ = Sandbox::detect();
    }
    #[test]
    fn fail_closed() {
        let s = Sandbox {
            kind: SandboxKind::None,
            available: false,
        };
        assert!(s.fail_closed_if_required(true).is_err());
        assert!(s.fail_closed_if_required(false).is_ok());
    }
}
