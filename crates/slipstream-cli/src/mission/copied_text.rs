//! Only an explicit, adjacent Copy and collect may consult the pasteboard.
//! A change count proves freshness, never authorship. Independently require
//! the selected text from the bound window and compare before trimming.

use super::{MissionEnvironment, MissionObservation, SqlWorkerActuationFence};
use slipstream_compat::{DslCommand, IncrementalDslParser};
use slipstream_core::{ActuationFence, BoundProcessIdentity, OperatingMode};
use std::time::{Duration, Instant};

// In memory only. Never carry a pending read through a replan or resume.
pub(super) struct PendingCopy {
    owner: BoundProcessIdentity,
    epoch: u64,
    generation: i64,
    expires: Instant,
    fence: SqlWorkerActuationFence,
}

pub(super) struct ConfirmedCopy(PendingCopy);

fn owner(env: &dyn MissionEnvironment, obs: &MissionObservation) -> Option<BoundProcessIdentity> {
    if obs.secure_input_active || obs.observation_uncertain {
        return None;
    }
    env.current_observation_binding(obs)
        .0
        .filter(|b| b.pid != 0 && b.start_time_ticks != 0)
}

pub(super) fn paired(instruction: &str, next: Option<&str>) -> bool {
    if !next.is_some_and(|line| line.trim().eq_ignore_ascii_case("clipboard.collect")) {
        return false;
    }
    matches!(
        IncrementalDslParser::new(2000.0).parse_and_track_line(instruction.trim()),
        Ok(DslCommand::Hotkey { chord })
            if slipstream_core::safety::canonicalize_chord_for_signature(&chord) == "cmd+c"
    )
}

impl PendingCopy {
    pub(super) async fn before_dispatch(
        env: &dyn MissionEnvironment,
        obs: &MissionObservation,
        mode: OperatingMode,
        bound: Option<&BoundProcessIdentity>,
        epoch: u64,
        fence: SqlWorkerActuationFence,
    ) -> Option<Self> {
        if !matches!(mode, OperatingMode::Background | OperatingMode::Drive) {
            return None;
        }
        let owner = owner(env, obs)?;
        if bound.is_some_and(|b| (b.pid, b.start_time_ticks) != (owner.pid, owner.start_time_ticks))
            || env.current_cancel_epoch() != epoch
        {
            return None;
        }
        fence.check_active().ok()?;
        let generation = env.clipboard_generation().await?.checked_add(1)?;
        let copy = Self {
            owner,
            epoch,
            generation,
            fence,
            expires: Instant::now() + Duration::from_secs(2),
        };
        copy.current(env).then_some(copy)
    }

    // A posted shortcut is asynchronous. Wait briefly without holding an
    // input lease. No content is requested while waiting for the actual copy.
    pub(super) async fn after_dispatch(
        self,
        env: &dyn MissionEnvironment,
    ) -> Option<ConfirmedCopy> {
        let deadline = Instant::now() + Duration::from_millis(180);
        while self.current(env) && Instant::now() < deadline {
            let count = env.clipboard_generation().await?;
            if !self.current(env) || Instant::now() >= deadline {
                break;
            }
            if count == self.generation {
                return Some(ConfirmedCopy(self));
            }
            if count != self.generation - 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        None
    }

    fn current(&self, env: &dyn MissionEnvironment) -> bool {
        self.fence.check_active().is_ok()
            && self.epoch == env.current_cancel_epoch()
            && Instant::now() < self.expires
    }
}

impl ConfirmedCopy {
    pub(super) async fn collect(
        self,
        env: &dyn MissionEnvironment,
        obs: &MissionObservation,
    ) -> Option<String> {
        let ticket = self.0;
        let live = owner(env, obs)?;
        if live.pid != ticket.owner.pid
            || live.start_time_ticks != ticket.owner.start_time_ticks
            || !ticket.current(env)
            || env.clipboard_generation().await? != ticket.generation
            || !ticket.current(env)
        {
            return None;
        }
        let (selected, copied) = env
            .copy_contents(
                ticket.generation,
                &ticket.owner,
                ticket.epoch,
                ticket.expires,
            )
            .await?;
        if !ticket.current(env)
            || selected.len() > 65_536
            || selected.trim().is_empty()
            || selected != copied
            || env.clipboard_generation().await? != ticket.generation
            || !ticket.current(env)
        {
            return None;
        }
        // Only the verified selection can become a note.
        Some(selected.trim().to_owned())
    }
}
