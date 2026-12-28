//! Supervised child-process Accessibility worker (WP11, ported from NVIDIA NOCA's
//! `Slot0SemanticWorkerSupervisor` / `PipeSemanticWorkerClient` pattern).
//!
//! Isolates native macOS `AXUIElement` FFI walks into a single-slot supervised child process
//! speaking newline-delimited JSON over a private stdin/stdout pipe:
//! - Enforces a hard wall-clock deadline per request (`300 ms` default).
//! - Kills and reaps hung or crashed children immediately without wedging the main daemon.
//! - Increments a monotonic `worker_generation` on every replacement so stale semantic
//!   observations are automatically invalidated by `PreflightFreshnessGuard`.

use serde::{Deserialize, Serialize};
use slipstream_core::{AxElement, PlatformError, RectPx};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub const DEFAULT_AX_WORKER_DEADLINE_MS: u64 = 300;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum AxWorkerCommand {
    SnapshotAccessibility {
        target_pid: u32,
    },
    SnapshotFocusedElement {
        target_pid: u32,
    },
    ScanWindow {
        target_pid: u32,
        windows: Vec<RectPx>,
    },
    InspectVisualWindow {
        target_pid: u32,
        window_id: u64,
        rect: RectPx,
    },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AxWorkerRequest {
    pub req_id: u64,
    #[serde(flatten)]
    pub command: AxWorkerCommand,
}

/// No labels or typed values in this census. Button geometry is available
/// only when an entire single-window hierarchy could be inspected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowScan {
    pub masks: Vec<RectPx>,
    pub windows: Vec<RectPx>,
    pub buttons: Option<Vec<(RectPx, bool)>>,
    /// True only for one window containing direct, ordinary button children.
    /// Included in the equality check across all three capture boundaries.
    #[serde(default)]
    pub flat_buttons: bool,
}

#[cfg(target_os = "macos")]
impl WindowScan {
    pub(super) fn has_complete_refresh(&self, count: usize) -> bool {
        self.flat_buttons
            && count > 0
            && self.masks.is_empty()
            && self.windows.len() == 1
            && self.buttons.as_ref().is_some_and(|b| b.len() == count)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AxWorkerResponse {
    pub req_id: u64,
    #[serde(default)]
    pub elements: Vec<AxElement>,
    #[serde(default)]
    pub focused: Option<AxElement>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan: Option<WindowScan>,
    /// End of a complete post-image traversal, before serialization and IPC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspected_at: Option<std::time::SystemTime>,
}

struct LiveWorkerChild {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

// A cancelled write or read may leave either end in the middle of a JSON line.
// Drop that child (spawned with kill_on_drop) before unlocking the slot. A task
// still waiting for the mutex never owns this guard.
struct PendingReply<'a> {
    slot: &'a mut Option<LiveWorkerChild>,
    generation: &'a AtomicU64,
    in_flight: bool,
}

impl Drop for PendingReply<'_> {
    fn drop(&mut self) {
        if self.in_flight {
            self.generation.fetch_add(1, Ordering::SeqCst);
            self.slot.take();
        }
    }
}

pub struct SupervisedAxWorker {
    program: PathBuf,
    args: Vec<String>,
    deadline: Duration,
    generation: AtomicU64,
    next_req_id: AtomicU64,
    slot: tokio::sync::Mutex<Option<LiveWorkerChild>>,
}

impl SupervisedAxWorker {
    pub fn for_current_exe(deadline: Duration) -> Self {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("slipstream"));
        Self::with_command(exe, vec!["ax-worker".into()], deadline)
    }

    pub fn with_command(program: PathBuf, args: Vec<String>, deadline: Duration) -> Self {
        Self {
            program,
            args,
            deadline,
            generation: AtomicU64::new(1),
            next_req_id: AtomicU64::new(1),
            slot: tokio::sync::Mutex::new(None),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Returns true if the current executable looks like the real `slipstream` binary (and not a
    /// `cargo test` harness binary) and in-process AX override is not set.
    pub fn should_use_subprocess_default() -> bool {
        if cfg!(test) {
            return false;
        }
        if std::env::var("SLIPSTREAM_IN_PROCESS_AX").ok().as_deref() == Some("1") {
            return false;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let name = exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        name == "slipstream" || name == "slipstream.exe" || name == "slipstream-engine"
    }

    async fn kill_and_replace_locked(&self, slot: &mut Option<LiveWorkerChild>) {
        // Invalidate before the first await, even if the reap is cancelled.
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(mut live) = slot.take() {
            let _ = live.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(120), live.child.wait()).await;
        }
    }

    async fn ensure_spawned_locked(
        &self,
        slot: &mut Option<LiveWorkerChild>,
    ) -> Result<(), PlatformError> {
        if let Some(live) = slot.as_mut()
            && matches!(live.child.try_wait(), Ok(Some(_)) | Err(_))
        {
            self.kill_and_replace_locked(slot).await;
        }
        if slot.is_none() {
            let mut cmd = Command::new(&self.program);
            cmd.args(&self.args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let mut child = cmd.spawn().map_err(|e| {
                PlatformError::Backend(format!("Failed to spawn supervised AX worker: {e}"))
            })?;
            let stdin = child.stdin.take().ok_or_else(|| {
                PlatformError::Backend("Supervised AX worker missing stdin pipe".into())
            })?;
            let stdout = child.stdout.take().ok_or_else(|| {
                PlatformError::Backend("Supervised AX worker missing stdout pipe".into())
            })?;
            *slot = Some(LiveWorkerChild {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            });
        }
        Ok(())
    }

    /// An optional startup hint. Never wait for, reap, or replace a worker
    /// already servicing a request. No target or command is sent here.
    #[cfg(any(target_os = "macos", test))]
    pub(super) async fn prepare_if_idle(&self) {
        if let Ok(mut slot) = self.slot.try_lock()
            && slot.is_none()
        {
            // A failed hint leaves the normal, error-reporting request path intact.
            let _ = self.ensure_spawned_locked(&mut slot).await;
        }
    }

    pub async fn request(
        &self,
        command: AxWorkerCommand,
    ) -> Result<(AxWorkerResponse, u64), PlatformError> {
        let mut slot = self.slot.lock().await;
        let req_deadline = match &command {
            AxWorkerCommand::ScanWindow { .. }
                if self.deadline >= Duration::from_millis(DEFAULT_AX_WORKER_DEADLINE_MS) =>
            {
                self.deadline.max(Duration::from_millis(1_400))
            }
            _ => self.deadline,
        };
        let req_id = self.next_req_id.fetch_add(1, Ordering::SeqCst);
        let req = AxWorkerRequest { req_id, command };
        let mut encoded = serde_json::to_string(&req)
            .map_err(|e| PlatformError::Backend(format!("AX worker encode error: {e}")))?;
        encoded.push('\n');

        self.ensure_spawned_locked(&mut slot).await?;
        let mut pending = PendingReply {
            slot: &mut slot,
            generation: &self.generation,
            in_flight: true,
        };
        let live = pending.slot.as_mut().expect("worker spawned");
        let io_future = async {
            live.stdin
                .write_all(encoded.as_bytes())
                .await
                .map_err(|e| format!("stdin write failed: {e}"))?;
            live.stdin
                .flush()
                .await
                .map_err(|e| format!("stdin flush failed: {e}"))?;
            let mut line = String::new();
            let n = live
                .stdout
                .read_line(&mut line)
                .await
                .map_err(|e| format!("stdout read failed: {e}"))?;
            if n == 0 {
                return Err("AX worker closed stdout unexpectedly (EOF)".to_string());
            }
            let resp: AxWorkerResponse = serde_json::from_str(line.trim())
                .map_err(|e| format!("AX worker invalid JSON response: {e}"))?;
            if resp.req_id != req_id {
                return Err(format!(
                    "AX worker protocol mismatch: expected req_id={req_id}, got {}",
                    resp.req_id
                ));
            }
            Ok(resp)
        };

        let result = tokio::time::timeout(req_deadline, io_future).await;
        pending.in_flight = false;
        drop(pending);
        match result {
            Ok(Ok(resp)) => {
                let gen_now = self.generation();
                Ok((resp, gen_now))
            }
            Ok(Err(proto_err)) => {
                self.kill_and_replace_locked(&mut slot).await;
                Err(PlatformError::Backend(proto_err))
            }
            Err(_) => {
                self.kill_and_replace_locked(&mut slot).await;
                Err(PlatformError::AccessibilityTimeout)
            }
        }
    }

    pub async fn snapshot_accessibility(
        &self,
        target_pid: u32,
    ) -> Result<(Vec<AxElement>, u64), PlatformError> {
        let (resp, gen_now) = self
            .request(AxWorkerCommand::SnapshotAccessibility { target_pid })
            .await?;
        if let Some(err) = resp.error {
            return Err(PlatformError::Backend(err));
        }
        Ok((resp.elements, gen_now))
    }

    pub async fn snapshot_focused_element(
        &self,
        target_pid: u32,
    ) -> Result<(Option<AxElement>, u64), PlatformError> {
        let (resp, gen_now) = self
            .request(AxWorkerCommand::SnapshotFocusedElement { target_pid })
            .await?;
        if let Some(err) = resp.error {
            return Err(PlatformError::Backend(err));
        }
        Ok((resp.focused, gen_now))
    }

    pub async fn shutdown(&self) {
        let mut slot = self.slot.lock().await;
        if let Some(mut live) = slot.take() {
            self.generation.fetch_add(1, Ordering::SeqCst);
            let _ = live.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(100), live.child.wait()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preparation_never_queues_a_read_or_replaces_an_active_worker() {
        let worker = SupervisedAxWorker::with_command(
            PathBuf::from("/usr/bin/python3"),
            vec![
                "-u".into(),
                "-c".into(),
                r#"import sys,json
for n,line in enumerate(sys.stdin,1):
    req = json.loads(line)
    assert n == req["req_id"] == 1 and req["target_pid"] == 777
    print(json.dumps({"req_id":1,"elements":[],"focused":None,"error":None}))
"#
                .into(),
            ],
            Duration::from_millis(500),
        );
        let slot = worker.slot.lock().await;
        tokio::time::timeout(Duration::from_millis(100), worker.prepare_if_idle())
            .await
            .expect("preparation must not wait for an active request");
        assert!(slot.is_none());
        drop(slot);
        worker.prepare_if_idle().await;
        let pid = worker.slot.lock().await.as_ref().unwrap().child.id();
        assert!(pid.is_some());
        worker.prepare_if_idle().await;
        assert_eq!(worker.slot.lock().await.as_ref().unwrap().child.id(), pid);
        let (items, generation) = worker.snapshot_accessibility(777).await.unwrap();
        assert!(items.is_empty());
        assert_eq!(generation, 1);
        worker.shutdown().await;
        assert!(worker.slot.lock().await.is_none());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn cancelling_a_partial_reply_retires_the_worker_before_the_next_request() {
        let name = format!(
            "slipstream-ax-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let ready = std::env::temp_dir().join(name);
        let script = r#"import json, sys, time
for line in sys.stdin:
    req = json.loads(line)
    if req["req_id"] == 1:
        sys.stdout.write('{"req_id":1,')
        sys.stdout.flush()
        open(sys.argv[1], 'x').close()
        time.sleep(20)
    else:
        print(json.dumps({"req_id":req["req_id"], "elements":[], "focused":None, "error":None}))
"#;
        let worker = SupervisedAxWorker::with_command(
            PathBuf::from("/usr/bin/python3"),
            vec![
                "-u".into(),
                "-c".into(),
                script.into(),
                ready.to_string_lossy().into_owned(),
            ],
            Duration::from_secs(6),
        );
        {
            let mut request = std::pin::pin!(worker.snapshot_accessibility(123));
            tokio::select! {
                r = &mut request => panic!("unexpected partial reply {r:?}"),
                _ = async {
                    while !ready.is_file() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                } => {}
            }
            // A cancelled waiter must not disturb the request that owns the pipe.
            assert!(
                tokio::time::timeout(Duration::from_millis(5), worker.snapshot_accessibility(456),)
                    .await
                    .is_err()
            );
            assert_eq!(worker.generation(), 1);
        }
        std::fs::remove_file(ready).unwrap();
        assert_eq!(worker.generation(), 2);
        assert!(worker.slot.lock().await.is_none());
        let (items, current) = worker.snapshot_accessibility(789).await.unwrap();
        assert!(items.is_empty());
        assert_eq!(current, 2);
        worker.shutdown().await;
        assert_eq!(worker.generation(), 3);
        worker.shutdown().await;
        assert_eq!(worker.generation(), 3);
    }

    #[tokio::test]
    async fn hung_worker_is_killed_bumps_generation_and_respawns_cleanly() {
        // Keep interpreter imports out of the worker's 250 ms deadline. The
        // first child must see requests 1 and 2. Only a new child can accept 3.
        let request = |req_id, target_pid| {
            serde_json::to_string(&AxWorkerRequest {
                req_id,
                command: AxWorkerCommand::SnapshotAccessibility { target_pid },
            })
            .unwrap()
        };
        let stalled = request(2, 99999);
        let marker = std::env::temp_dir().join(format!(
            "slipstream-ax-stall-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Use builtins only. No sleep subprocess can outlive the test.
        let script = r#"
set -Ceu
IFS= read -r request
case "$request" in
  "$1") printf '%s\n' '{"req_id":1,"elements":[]}'
        IFS= read -r request
        [ "$request" = "$2" ]
        printf '%s' "$request" > "$4" ;;
  "$3") printf '%s\n' '{"req_id":3,"elements":[]}' ;;
  *) exit 1 ;;
esac
IFS= read -r unexpected
exit 1
"#;
        let worker = SupervisedAxWorker::with_command(
            PathBuf::from("/bin/sh"),
            vec![
                "-c".into(),
                script.into(),
                "ax-fixture".into(),
                request(1, 123),
                stalled.clone(),
                request(3, 123),
                marker.to_str().unwrap().to_owned(),
            ],
            Duration::from_millis(250),
        );
        assert_eq!(worker.generation(), 1);
        let (els, gen1) = worker.snapshot_accessibility(123).await.expect("req 1 ok");
        assert!(els.is_empty());
        assert_eq!(gen1, 1);

        // Trigger timeout -> child killed, generation bumped from 1 to 2!
        let err =
            tokio::time::timeout(Duration::from_secs(5), worker.snapshot_accessibility(99999))
                .await
                .expect("worker supervision must not hang")
                .expect_err("hung pid should time out");
        let observed = std::fs::read_to_string(&marker).expect("worker received request 2");
        std::fs::remove_file(marker).unwrap();
        assert_eq!(observed, stalled);
        assert_eq!(err, PlatformError::AccessibilityTimeout);
        assert_eq!(worker.generation(), 2);
        assert!(worker.slot.lock().await.is_none());

        // Next call lazily respawns a clean worker under generation 2
        let (_, gen2) = worker
            .snapshot_accessibility(123)
            .await
            .expect("respawned worker ok");
        assert_eq!(gen2, 2);
        worker.shutdown().await;
        assert_eq!(worker.generation(), 3);
        assert!(worker.slot.lock().await.is_none());
    }
}
