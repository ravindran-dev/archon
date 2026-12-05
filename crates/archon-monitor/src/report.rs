//! The build report: what a sandboxed build actually did, and whether
//! anything was flagged. This is what `archon install --report` shows
//! before the user is asked to confirm installing the built package.

use archon_monitor_common::SyscallEvent;

use crate::policy::FlagReason;

pub struct FlaggedEvent {
    pub event: SyscallEvent,
    pub reason: FlagReason,
}

pub struct BuildReport {
    pub package: String,
    pub total_events: usize,
    pub lost_events: u64,
    pub flagged: Vec<FlaggedEvent>,
}

impl BuildReport {
    pub fn is_clean(&self) -> bool {
        self.total_events > 0 && self.lost_events == 0 && self.flagged.is_empty()
    }
}

impl std::fmt::Display for BuildReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "Build report for {}", self.package)?;
        writeln!(f, "  {} syscall event(s) observed", self.total_events)?;
        if self.lost_events > 0 {
            writeln!(
                f,
                "  monitoring inconclusive: {} event(s) lost; installation blocked",
                self.lost_events
            )?;
        }
        if self.total_events == 0 && self.flagged.is_empty() {
            writeln!(
                f,
                "  monitoring inconclusive: no syscall events captured; installation blocked"
            )?;
            return Ok(());
        }
        if self.is_clean() {
            writeln!(f, "  no policy violations — nothing flagged")?;
            return Ok(());
        }
        if !self.flagged.is_empty() {
            writeln!(f, "  {} event(s) FLAGGED:", self.flagged.len())?;
        }
        for flagged in &self.flagged {
            writeln!(
                f,
                "    [{}] pid={} comm={} — {}",
                flagged.event.timestamp_ns,
                flagged.event.pid,
                flagged.event.comm_str(),
                flagged.reason
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archon_monitor_common::EventKind;

    #[test]
    fn empty_monitor_report_does_not_authorize_installation() {
        let report = BuildReport {
            package: "scanner".into(),
            total_events: 0,
            lost_events: 0,
            flagged: vec![],
        };
        assert!(
            !report.is_clean(),
            "capturing no events is inconclusive, not a clean build"
        );
        assert!(report.to_string().contains("inconclusive"));
    }

    #[test]
    fn clean_report_says_so() {
        let report = BuildReport {
            package: "tty-clock".into(),
            total_events: 42,
            lost_events: 0,
            flagged: vec![],
        };
        assert!(report.is_clean());
        let text = report.to_string();
        assert!(text.contains("42 syscall"));
        assert!(text.contains("nothing flagged"));
    }

    #[test]
    fn lost_events_block_installation_even_after_observation() {
        let report = BuildReport {
            package: "demo".into(),
            total_events: 10,
            lost_events: 3,
            flagged: vec![],
        };
        assert!(!report.is_clean());
        assert!(report.to_string().contains("3 event(s) lost"));
    }

    #[test]
    fn flagged_report_lists_reasons() {
        let event = SyscallEvent::zeroed(EventKind::Exec);
        let report = BuildReport {
            package: "evil-pkg".into(),
            total_events: 10,
            lost_events: 0,
            flagged: vec![FlaggedEvent {
                event,
                reason: FlagReason::UnexpectedExec {
                    path: "/tmp/payload".into(),
                },
            }],
        };
        assert!(!report.is_clean());
        let text = report.to_string();
        assert!(text.contains("FLAGGED"));
        assert!(text.contains("/tmp/payload"));
    }
}
