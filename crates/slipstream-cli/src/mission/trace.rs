//! Optional aggregate diagnostics, separate from the authoritative mission DB.
//! Do not accept free-form strings here. Even a refused directive may contain
//! the user's text, a private path, a planner response or clipboard contents.

use serde::Serialize;
use std::io::Write;
use std::path::PathBuf;

#[derive(Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(super) enum Event {
    ObservationUncertain {
        frame_none: bool,
        ax_empty: bool,
        missing_live_pid_identity: bool,
        secure_input_active: bool,
    },
    ContextCompacted {
        step: u32,
        handoff_seq: u32,
        archived_notes: usize,
    },
    Plan {
        step: u32,
        has_frame: bool,
        ax_count: usize,
        directive_count: usize,
    },
    ClipboardCollect {
        step: u32,
        bytes: usize,
    },
    FileWriteDesktop {
        step: u32,
        entries: usize,
        bytes: usize,
    },
    AssessorRejectedCompletion {
        step: u32,
        unmet_count: usize,
    },
    PauseHalt {
        step: u32,
    },
    ExecOk {
        step: u32,
        ms: u64,
    },
}

#[derive(Serialize)]
struct Record {
    ts_ms: u64,
    #[serde(flatten)]
    event: Event,
}

pub(super) fn record(event: Event) {
    // Check once per process. Default operation never creates a second
    // per-step journal, builds a JSON object or opens a trace file.
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| {
        !cfg!(test) && requested(std::env::var_os("SLIPSTREAM_MISSION_TRACE").as_deref())
    });
    let _ = record_if(enabled, event, || {
        // Keep older free-form traces out of a new diagnostics export.
        super::default_missions_db_path().with_file_name("mission-counts.jsonl")
    });
}

fn requested(value: Option<&std::ffi::OsStr>) -> bool {
    value == Some(std::ffi::OsStr::new("1"))
}

fn record_if(enabled: bool, event: Event, path: impl FnOnce() -> PathBuf) -> std::io::Result<()> {
    if !enabled {
        return Ok(());
    }
    let mut line = serde_json::to_vec(&Record {
        ts_ms: super::now_ms(),
        event,
    })?;
    line.push(b'\n');
    let mut file = std::fs::OpenOptions::new();
    file.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    file.open(path())?.write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn tracing_requires_explicit_opt_in_and_skips_path_resolution_when_off() {
        for value in [None, Some(""), Some("0"), Some("true"), Some("01")] {
            assert!(!requested(value.map(std::ffi::OsStr::new)));
        }
        assert!(requested(Some(std::ffi::OsStr::new("1"))));
        record_if(false, Event::PauseHalt { step: 3 }, || {
            panic!("opened a path")
        })
        .unwrap();
    }

    #[test]
    fn opted_in_diagnostics_append_only_fixed_events_and_numeric_or_boolean_fields() {
        let file =
            std::env::temp_dir().join(format!("slipstream-trace-{}.jsonl", uuid::Uuid::new_v4()));
        let events = [
            Event::ObservationUncertain {
                frame_none: false,
                ax_empty: true,
                missing_live_pid_identity: true,
                secure_input_active: false,
            },
            Event::ContextCompacted {
                step: 1,
                handoff_seq: 1,
                archived_notes: 7,
            },
            Event::Plan {
                step: 2,
                has_frame: true,
                ax_count: 5,
                directive_count: 2,
            },
            Event::ClipboardCollect { step: 3, bytes: 7 },
            Event::FileWriteDesktop {
                step: 4,
                entries: 3,
                bytes: 10,
            },
            Event::AssessorRejectedCompletion {
                step: 5,
                unmet_count: 2,
            },
            Event::PauseHalt { step: 6 },
            Event::ExecOk { step: 7, ms: 23 },
        ];
        for event in events {
            record_if(true, event, || file.clone()).unwrap();
        }
        let lines = std::fs::read_to_string(&file).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        std::fs::remove_file(&file).unwrap();
        let mut rows: Vec<Value> = lines
            .lines()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect();
        let names = [
            "observation_uncertain",
            "context_compacted",
            "plan",
            "clipboard_collect",
            "file_write_desktop",
            "assessor_rejected_completion",
            "pause_halt",
            "exec_ok",
        ];
        assert_eq!(rows.len(), names.len());
        for (row, expected) in rows.iter_mut().zip(names) {
            let fields = row.as_object_mut().unwrap();
            assert!(fields.remove("ts_ms").unwrap().is_u64());
            assert_eq!(fields.remove("event"), Some(json!(expected)));
            assert!(fields.values().all(|v| v.is_u64() || v.is_boolean()));
        }
        assert_eq!(rows.last(), Some(&json!({"step":7, "ms":23})));
    }
}
