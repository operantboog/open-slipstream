//! WP11 — NOCA-inspired reliability contracts for autonomous missions.
//!
//! Provides five zero-overhead native Rust primitives ported from NVIDIA NOCA's
//! reliability architecture:
//! 1. Observation-bound action freshness (`ObservationStateHeader`, `PreflightFreshnessGuard`).
//! 2. Evidence-gated completion verification (`RequirementItem`, `ObservationEvidence`,
//!    `CompletionAssessment`, `validate_completion_assessment`).
//! 3. Compact step ledger + safe 5-section context compaction (`StepLedgerEntry`,
//!    `ContextCompactor`, `read_archived_history_page`).
//! 4. Skill-bundled planning & verification checklists (`MissionSkill`, `SkillLibrary`).
//! 5. Crash reconciliation, config-fingerprint lock on resume, and conservative JSON
//!    string-container argument repair (`MissionConfigFingerprint`, `repair_json_string_containers`).

use crate::platform::{BoundProcessIdentity, RectPx};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

// =============================================================================
// 1. OBSERVATION-BOUND ACTION CONTRACT (state_id + generation + resource_epoch)
// =============================================================================

pub const DEFAULT_OBSERVATION_TTL_MS: u64 = 15_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservationStateHeader {
    pub state_id: String,
    pub root_generation: u64,
    pub resource_epoch: u64,
    pub active_app: String,
    pub window_title: String,
    pub bound_pid: Option<u32>,
    pub bound_start_time_ticks: Option<u64>,
    pub frame_dims: (u32, u32),
    pub window_rect: Option<RectPx>,
    pub ax_digest_sha256: String,
    pub created_at_ms: u64,
    pub ttl_ms: u64,
}

impl ObservationStateHeader {
    #[allow(clippy::too_many_arguments)]
    pub fn mint(
        seq: u64,
        root_generation: u64,
        resource_epoch: u64,
        active_app: impl Into<String>,
        window_title: impl Into<String>,
        bound: Option<&BoundProcessIdentity>,
        frame_dims: (u32, u32),
        window_rect: Option<RectPx>,
        ax_digest_sha256: impl Into<String>,
        created_at_ms: u64,
    ) -> Self {
        let active_app = active_app.into();
        let window_title = window_title.into();
        let ax_digest_sha256 = ax_digest_sha256.into();
        let mut h = Sha256::new();
        h.update(seq.to_le_bytes());
        h.update(root_generation.to_le_bytes());
        h.update(resource_epoch.to_le_bytes());
        h.update(active_app.as_bytes());
        h.update(ax_digest_sha256.as_bytes());
        let dig = h.finalize();
        let short_hex = format!("{:02x}{:02x}{:02x}", dig[0], dig[1], dig[2]);
        Self {
            state_id: format!("obs_{seq:04}_{short_hex}"),
            root_generation,
            resource_epoch,
            active_app,
            window_title,
            bound_pid: bound.map(|b| b.pid),
            bound_start_time_ticks: bound.map(|b| b.start_time_ticks),
            frame_dims,
            window_rect,
            ax_digest_sha256,
            created_at_ms,
            ttl_ms: DEFAULT_OBSERVATION_TTL_MS,
        }
    }

    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.created_at_ms) > self.ttl_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionabilityVerdict {
    Actionable,
    Stale { reason: String },
}

impl ActionabilityVerdict {
    pub fn is_actionable(&self) -> bool {
        matches!(self, Self::Actionable)
    }
}

/// Validates whether a planned action bound to `bound_state` is still actionable against
/// `live_state`. Intentionally ignores raw pixel-hash churn so animations/blinking cursors
/// never cause false stale-state loops.
pub struct PreflightFreshnessGuard;

impl PreflightFreshnessGuard {
    pub fn check_actionable(
        bound_state: &ObservationStateHeader,
        live_state: &ObservationStateHeader,
        now_ms: u64,
        allow_same_batch_epoch_advance: bool,
    ) -> ActionabilityVerdict {
        if bound_state.is_expired(now_ms) {
            return ActionabilityVerdict::Stale {
                reason: format!(
                    "Observation {} expired after {} ms; re-observe before mutating.",
                    bound_state.state_id, bound_state.ttl_ms
                ),
            };
        }
        if bound_state.root_generation != live_state.root_generation {
            return ActionabilityVerdict::Stale {
                reason: format!(
                    "Root/AX worker generation changed ({} -> {}) since {}; re-observe.",
                    bound_state.root_generation, live_state.root_generation, bound_state.state_id
                ),
            };
        }
        if !allow_same_batch_epoch_advance
            && bound_state.resource_epoch != live_state.resource_epoch
        {
            return ActionabilityVerdict::Stale {
                reason: format!(
                    "Target resource epoch advanced ({} -> {}) since {}.",
                    bound_state.resource_epoch, live_state.resource_epoch, bound_state.state_id
                ),
            };
        }
        if !bound_state
            .active_app
            .eq_ignore_ascii_case(&live_state.active_app)
        {
            return ActionabilityVerdict::Stale {
                reason: format!(
                    "Active application changed (\"{}\" -> \"{}\") since {}.",
                    bound_state.active_app, live_state.active_app, bound_state.state_id
                ),
            };
        }
        if let (Some(bp), Some(lp)) = (bound_state.bound_pid, live_state.bound_pid)
            && bp != lp
        {
            return ActionabilityVerdict::Stale {
                reason: format!(
                    "Target PID changed ({bp} -> {lp}) since {}.",
                    bound_state.state_id
                ),
            };
        }
        if let (Some(bt), Some(lt)) = (
            bound_state.bound_start_time_ticks,
            live_state.bound_start_time_ticks,
        ) && bt != lt
        {
            return ActionabilityVerdict::Stale {
                reason: format!(
                    "Target process start_time changed since {}.",
                    bound_state.state_id
                ),
            };
        }
        if bound_state.frame_dims != live_state.frame_dims {
            return ActionabilityVerdict::Stale {
                reason: format!(
                    "Display/frame geometry changed ({:?} -> {:?}) since {}.",
                    bound_state.frame_dims, live_state.frame_dims, bound_state.state_id
                ),
            };
        }
        if let (Some(br), Some(lr)) = (bound_state.window_rect, live_state.window_rect) {
            let dx = (br.x - lr.x).abs();
            let dy = (br.y - lr.y).abs();
            let dw = (br.width as i64 - lr.width as i64).abs();
            let dh = (br.height as i64 - lr.height as i64).abs();
            if dx > 24 || dy > 24 || dw > 24 || dh > 24 {
                return ActionabilityVerdict::Stale {
                    reason: format!(
                        "Bound window geometry shifted significantly since {}.",
                        bound_state.state_id
                    ),
                };
            }
        }
        ActionabilityVerdict::Actionable
    }
}

// =============================================================================
// 2. DATE PARSING & EVIDENCE-GATED COMPLETION CONTRACT
// =============================================================================

/// Pure Gregorian civil-date conversion (Howard Hinnant algorithm): returns days since 1970-01-01.
pub fn ymd_to_unix_days(year: i32, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(1970..=2200).contains(&year) {
        return None;
    }
    let y = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let d = day as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    // Validate round-trip to reject invalid dates like Feb 30
    let (ry, rm, rd) = unix_days_to_ymd(days);
    if ry == year && rm == month && rd == day {
        Some(days)
    } else {
        None
    }
}

pub fn unix_days_to_ymd(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

pub fn parse_iso_ymd(s: &str) -> Option<(i32, u32, u32)> {
    let t = s.trim();
    if t.len() < 10 {
        return None;
    }
    let prefix = &t[..10];
    let bytes = prefix.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let y: i32 = prefix[0..4].parse().ok()?;
    let m: u32 = prefix[5..7].parse().ok()?;
    let d: u32 = prefix[8..10].parse().ok()?;
    ymd_to_unix_days(y, m, d)?;
    Some((y, m, d))
}

pub fn subtract_days_ymd(ymd: &str, days: i64) -> Option<String> {
    let (y, m, d) = parse_iso_ymd(ymd)?;
    let base = ymd_to_unix_days(y, m, d)?;
    let (ny, nm, nd) = unix_days_to_ymd(base - days);
    Some(format!("{ny:04}-{nm:02}-{nd:02}"))
}

fn month_name_to_num(m: &str) -> Option<u32> {
    match m.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

/// Extracts normalized `YYYY-MM-DD` dates from arbitrary UI/note/clipboard text, recognizing:
/// - ISO dates (`2026-12-19`)
/// - Named-month dates (`December 19, 2026`, `Dec 19 2026`, `19 Dec 2026`)
/// - US slash dates (`12/19/2026`)
pub fn extract_iso_dates_from_text(text: &str) -> Vec<String> {
    static ISO_RE: OnceLock<Regex> = OnceLock::new();
    static MONTH_FIRST_RE: OnceLock<Regex> = OnceLock::new();
    static DAY_FIRST_RE: OnceLock<Regex> = OnceLock::new();
    static SLASH_RE: OnceLock<Regex> = OnceLock::new();
    static SHORT_SLASH_RE: OnceLock<Regex> = OnceLock::new();

    let iso_re = ISO_RE.get_or_init(|| Regex::new(r"\b(20\d{2})-(\d{2})-(\d{2})\b").unwrap());
    let mf_re = MONTH_FIRST_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t|tember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\.?\s+(\d{1,2})(?:st|nd|rd|th)?(?:,|\s)+\s*(20\d{2})\b").unwrap()
    });
    let df_re = DAY_FIRST_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(\d{1,2})(?:st|nd|rd|th)?\s+(jan(?:uary)?|feb(?:ruary)?|mar(?:ch)?|apr(?:il)?|may|jun(?:e)?|jul(?:y)?|aug(?:ust)?|sep(?:t|tember)?|oct(?:ober)?|nov(?:ember)?|dec(?:ember)?)\.?(?:,|\s)+\s*(20\d{2})\b").unwrap()
    });
    let slash_re =
        SLASH_RE.get_or_init(|| Regex::new(r"\b(\d{1,2})/(\d{1,2})/(20\d{2})\b").unwrap());
    let short_slash_re =
        SHORT_SLASH_RE.get_or_init(|| Regex::new(r"\b(\d{1,2})/(\d{1,2})/(\d{2})\b").unwrap());

    let mut found = Vec::new();
    let mut push_valid = |y: i32, m: u32, d: u32| {
        if ymd_to_unix_days(y, m, d).is_some() {
            let s = format!("{y:04}-{m:02}-{d:02}");
            if !found.contains(&s) {
                found.push(s);
            }
        }
    };

    for cap in iso_re.captures_iter(text) {
        if let (Ok(y), Ok(m), Ok(d)) = (
            cap[1].parse::<i32>(),
            cap[2].parse::<u32>(),
            cap[3].parse::<u32>(),
        ) {
            push_valid(y, m, d);
        }
    }
    for cap in mf_re.captures_iter(text) {
        if let (Some(m), Ok(d), Ok(y)) = (
            month_name_to_num(&cap[1]),
            cap[2].parse::<u32>(),
            cap[3].parse::<i32>(),
        ) {
            push_valid(y, m, d);
        }
    }
    for cap in df_re.captures_iter(text) {
        if let (Ok(d), Some(m), Ok(y)) = (
            cap[1].parse::<u32>(),
            month_name_to_num(&cap[2]),
            cap[3].parse::<i32>(),
        ) {
            push_valid(y, m, d);
        }
    }
    for cap in slash_re.captures_iter(text) {
        if let (Ok(m), Ok(d), Ok(y)) = (
            cap[1].parse::<u32>(),
            cap[2].parse::<u32>(),
            cap[3].parse::<i32>(),
        ) {
            push_valid(y, m, d);
        }
    }
    for cap in short_slash_re.captures_iter(text) {
        if let (Ok(m), Ok(d), Ok(yy)) = (
            cap[1].parse::<u32>(),
            cap[2].parse::<u32>(),
            cap[3].parse::<i32>(),
        ) {
            push_valid(2000 + yy, m, d);
        }
    }
    found.sort();
    found
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementKind {
    DesktopFileSaved,
    ScreenshotProvided,
    DateCutoffReached { cutoff_ymd: String, days: u32 },
    ContentCollected,
    SkillVerification { skill_name: String },
    GoalCompletion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementItem {
    pub id: String,
    pub kind: RequirementKind,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Observation,
    ClipboardCollect,
    MemoryNote,
    FileWriteDesktop,
    ScreenshotSaved,
    SpreadsheetPaste,
    StepRecord,
    HistoricalReadOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservationEvidence {
    pub id: String,
    pub step: u32,
    pub kind: EvidenceKind,
    pub active_app: String,
    pub summary: String,
    #[serde(default)]
    pub observed_dates_ymd: Vec<String>,
    #[serde(default)]
    pub artifact_path: Option<String>,
    #[serde(default)]
    pub artifact_sha256: Option<String>,
    #[serde(default)]
    pub byte_count: Option<usize>,
    /// Read-only paged history lookups MUST have `eligible_for_citation = false` so older
    /// history pages cannot be laundered as fresh verification proof.
    pub eligible_for_citation: bool,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementOutcome {
    Satisfied,
    Unmet,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementAssessment {
    pub requirement_id: String,
    pub status: RequirementOutcome,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionAssessment {
    pub conclusion: String,
    pub requirements: Vec<RequirementAssessment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssessmentValidation {
    VerifiedComplete,
    NeedsCorrection {
        missing_requirement_ids: Vec<String>,
        invalid_citations: Vec<String>,
    },
    Incomplete {
        unmet_reasons: Vec<String>,
    },
}

fn parse_word_number(tok: &str) -> Option<u32> {
    if let Ok(n) = tok.parse::<u32>() {
        return Some(n);
    }
    match tok.to_ascii_lowercase().as_str() {
        "one" => Some(1),
        "two" => Some(2),
        "three" => Some(3),
        "four" => Some(4),
        "five" => Some(5),
        "six" => Some(6),
        "seven" => Some(7),
        "eight" => Some(8),
        "nine" => Some(9),
        "ten" => Some(10),
        "fourteen" => Some(14),
        "thirty" => Some(30),
        _ => None,
    }
}

/// Extracts verifiable mission requirements from the user goal, current local date (`YYYY-MM-DD`),
/// and matched skills' `## Verification` checklists.
pub fn extract_goal_requirements(
    goal: &str,
    current_date_ymd: Option<&str>,
    matched_skills: &[MissionSkill],
) -> Vec<RequirementItem> {
    let low = goal.to_ascii_lowercase();
    let mut reqs = Vec::new();

    let wants_desktop_file = (low.contains("desktop")
        && (low.contains("save")
            || low.contains("file")
            || low.contains("textedit")
            || low.contains(".txt")
            || low.contains(".md")
            || low.contains("write")))
        || low.contains("save it to a file")
        || low.contains("save to a file")
        || low.contains("save to file")
        || low.contains("write it to a file")
        || low.contains("export to a file");
    if wants_desktop_file {
        reqs.push(RequirementItem {
            id: "req_desktop_file".into(),
            kind: RequirementKind::DesktopFileSaved,
            description: "Save a non-empty verified output file on ~/Desktop.".into(),
        });
    }

    static DAYS_RE: OnceLock<Regex> = OnceLock::new();
    let days_re = DAYS_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:last|past|previous)\s+(\d+|one|two|three|four|five|six|seven|eight|nine|ten|fourteen|thirty)\s+days?\b").unwrap()
    });
    if let Some(cap) = days_re.captures(&low)
        && let Some(days) = parse_word_number(&cap[1])
        && days > 0
        && let Some(today) = current_date_ymd
        && let Some(cutoff_ymd) = subtract_days_ymd(today, days as i64)
    {
        reqs.push(RequirementItem {
            id: "req_date_cutoff".into(),
            kind: RequirementKind::DateCutoffReached {
                cutoff_ymd: cutoff_ymd.clone(),
                days,
            },
            description: format!(
                "Collect history back through {cutoff_ymd} (last {days} days from {today}) and observe a date at or before {cutoff_ymd}."
            ),
        });
    }

    let wants_collection = low.contains("collect")
        || low.contains("copy")
        || low.contains("extract")
        || low.contains("messages")
        || low.contains("chat")
        || low.contains("feedback")
        || low.contains("transcript");
    if wants_collection
        && (wants_desktop_file
            || reqs
                .iter()
                .any(|r| matches!(r.kind, RequirementKind::DateCutoffReached { .. })))
    {
        reqs.push(RequirementItem {
            id: "req_content_collected".into(),
            kind: RequirementKind::ContentCollected,
            description: "Record non-empty collected text via verbatim clipboard copy or notes."
                .into(),
        });
    }

    let negated_screenshot = low.contains("do not take a screenshot")
        || low.contains("don't take a screenshot")
        || low.contains("do not save a screenshot")
        || low.contains("don't save a screenshot")
        || low.contains("do not provide a screenshot")
        || low.contains("don't provide a screenshot")
        || low.contains("no screenshot")
        || low.contains("without a screenshot");
    let wants_screenshot = !negated_screenshot
        && (low.contains("provide a screenshot")
            || low.contains("take a screenshot")
            || low.contains("save a screenshot")
            || low.contains("capture a screenshot")
            || low.contains("screenshot of the finished")
            || low.contains("screenshot of the result")
            || low.contains("screenshot of the final")
            || low.contains("send me a screenshot")
            || low.contains("show me a screenshot"));
    if wants_screenshot {
        reqs.push(RequirementItem {
            id: "req_screenshot_saved".into(),
            kind: RequirementKind::ScreenshotProvided,
            description: "Save a verified screenshot of the finished result using `screenshot.save`."
                .into(),
        });
    }

    for skill in matched_skills {
        for (idx, item) in skill.verification_items.iter().enumerate() {
            reqs.push(RequirementItem {
                id: format!("req_skill_{}_{}", skill.name.replace('-', "_"), idx + 1),
                kind: RequirementKind::SkillVerification {
                    skill_name: skill.name.clone(),
                },
                description: item.clone(),
            });
        }
    }

    let only_screenshot_req = !reqs.is_empty()
        && reqs
            .iter()
            .all(|r| matches!(r.kind, RequirementKind::ScreenshotProvided));
    if reqs.is_empty() || only_screenshot_req {
        reqs.push(RequirementItem {
            id: "req_goal_done".into(),
            kind: RequirementKind::GoalCompletion,
            description: format!(
                "Satisfy the user's stated goal with cited observation evidence: {goal}"
            ),
        });
    }
    reqs
}

/// Evaluates deterministic evidence-backed requirements directly against the immutable
/// `evidence_log` without needing an LLM round-trip. Used both as a hard runtime gate
/// (preventing hallucinated completion) and as the default deterministic assessor in tests.
pub fn build_deterministic_assessment(
    requirements: &[RequirementItem],
    evidence_log: &[ObservationEvidence],
    proposed_conclusion: &str,
) -> CompletionAssessment {
    let mut assessed = Vec::with_capacity(requirements.len());
    let latest_eligible_obs = evidence_log
        .iter()
        .rev()
        .find(|e| e.eligible_for_citation)
        .map(|e| e.id.clone());

    for req in requirements {
        match &req.kind {
            RequirementKind::DesktopFileSaved => {
                let file_ev = evidence_log.iter().rev().find(|e| {
                    e.eligible_for_citation
                        && e.kind == EvidenceKind::FileWriteDesktop
                        && e.byte_count.unwrap_or(0) > 0
                });
                if let Some(ev) = file_ev {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Satisfied,
                        evidence_ids: vec![ev.id.clone()],
                        rationale: format!(
                            "Verified Desktop file write ({} bytes).",
                            ev.byte_count.unwrap_or(0)
                        ),
                    });
                } else {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Unmet,
                        evidence_ids: Vec::new(),
                        rationale:
                            "No verified non-empty Desktop file write receipt exists in the evidence log yet."
                                .into(),
                    });
                }
            }
            RequirementKind::ScreenshotProvided => {
                let shot_ev = evidence_log.iter().rev().find(|e| {
                    e.eligible_for_citation
                        && e.kind == EvidenceKind::ScreenshotSaved
                        && e.byte_count.unwrap_or(0) > 0
                        && e.artifact_path.as_deref().is_some_and(|p| !p.is_empty())
                });
                if let Some(ev) = shot_ev {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Satisfied,
                        evidence_ids: vec![ev.id.clone()],
                        rationale: format!(
                            "Verified saved result screenshot ({} bytes).",
                            ev.byte_count.unwrap_or(0)
                        ),
                    });
                } else {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Unmet,
                        evidence_ids: Vec::new(),
                        rationale:
                            "No verified finished-result screenshot has been saved yet (emit `screenshot.save \"result.png\"` after verifying the final state)."
                                .into(),
                    });
                }
            }
            RequirementKind::DateCutoffReached { cutoff_ymd, days } => {
                let cutoff_days =
                    parse_iso_ymd(cutoff_ymd).and_then(|(y, m, d)| ymd_to_unix_days(y, m, d));
                let matching_ev = cutoff_days.and_then(|cut| {
                    evidence_log.iter().rev().find(|e| {
                        e.eligible_for_citation
                            && e.observed_dates_ymd.iter().any(|ds| {
                                parse_iso_ymd(ds)
                                    .and_then(|(y, m, d)| ymd_to_unix_days(y, m, d))
                                    .is_some_and(|obs_d| obs_d <= cut)
                            })
                    })
                });
                if let Some(ev) = matching_ev {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Satisfied,
                        evidence_ids: vec![ev.id.clone()],
                        rationale: format!(
                            "Observed date at or before {cutoff_ymd} ({days}-day cutoff) in {}.",
                            ev.id
                        ),
                    });
                } else {
                    let earliest_seen = evidence_log
                        .iter()
                        .filter(|e| e.eligible_for_citation)
                        .flat_map(|e| e.observed_dates_ymd.iter())
                        .min()
                        .cloned();
                    let detail = match earliest_seen {
                        Some(ref earliest) => format!(
                            "Earliest observed date is {earliest}, which is newer than cutoff {cutoff_ymd}. Keep scrolling earlier until a date <= {cutoff_ymd} is observed."
                        ),
                        None => format!(
                            "No message timestamp at or before {cutoff_ymd} has been observed yet."
                        ),
                    };
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Unmet,
                        evidence_ids: Vec::new(),
                        rationale: detail,
                    });
                }
            }
            RequirementKind::ContentCollected => {
                let content_ev = evidence_log.iter().rev().find(|e| {
                    e.eligible_for_citation
                        && matches!(
                            e.kind,
                            EvidenceKind::ClipboardCollect | EvidenceKind::MemoryNote
                        )
                        && e.byte_count.unwrap_or(1) > 0
                });
                if let Some(ev) = content_ev {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Satisfied,
                        evidence_ids: vec![ev.id.clone()],
                        rationale: format!("Collected content verified via {}.", ev.id),
                    });
                } else {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Unmet,
                        evidence_ids: Vec::new(),
                        rationale: "No collected clipboard or note content recorded yet.".into(),
                    });
                }
            }
            RequirementKind::SkillVerification { .. } | RequirementKind::GoalCompletion => {
                if let Some(ref obs_id) = latest_eligible_obs {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Satisfied,
                        evidence_ids: vec![obs_id.clone()],
                        rationale: "Supported by latest eligible mission observation.".into(),
                    });
                } else {
                    assessed.push(RequirementAssessment {
                        requirement_id: req.id.clone(),
                        status: RequirementOutcome::Unknown,
                        evidence_ids: Vec::new(),
                        rationale: "No eligible observation evidence recorded yet.".into(),
                    });
                }
            }
        }
    }

    CompletionAssessment {
        conclusion: proposed_conclusion.to_string(),
        requirements: assessed,
    }
}

/// Orchestrator-side enforcement of NOCA's Evidence-Gated Completion contract:
/// 1. Every required `RequirementItem` must appear in `assessment.requirements`.
/// 2. Every cited `evidence_id` must exist in `evidence_log` and have `eligible_for_citation == true`.
/// 3. Every `Satisfied` requirement must cite at least one valid, eligible observation ID.
/// 4. Any `Unmet` requirement rejects completion back to execution; citation/coverage bugs trigger
///    `NeedsCorrection` (up to 2 retries before `assessment_evidence_invalid` pause).
pub fn validate_completion_assessment(
    requirements: &[RequirementItem],
    evidence_log: &[ObservationEvidence],
    assessment: &CompletionAssessment,
) -> AssessmentValidation {
    let eligible_ids: HashSet<&str> = evidence_log
        .iter()
        .filter(|e| e.eligible_for_citation)
        .map(|e| e.id.as_str())
        .collect();
    let all_ids: HashSet<&str> = evidence_log.iter().map(|e| e.id.as_str()).collect();

    let mut by_req: HashMap<&str, &RequirementAssessment> = HashMap::new();
    for item in &assessment.requirements {
        by_req.insert(item.requirement_id.as_str(), item);
    }

    let mut missing_requirement_ids = Vec::new();
    let mut invalid_citations = Vec::new();
    let mut unmet_reasons = Vec::new();

    for req in requirements {
        let Some(assessed) = by_req.get(req.id.as_str()) else {
            missing_requirement_ids.push(req.id.clone());
            continue;
        };
        for cid in &assessed.evidence_ids {
            if !all_ids.contains(cid.as_str()) {
                invalid_citations.push(format!("{}:{cid} (unknown observation ID)", req.id));
            } else if !eligible_ids.contains(cid.as_str()) {
                invalid_citations.push(format!(
                    "{}:{cid} (read-only historical page cannot be cited as fresh evidence)",
                    req.id
                ));
            }
        }
        match assessed.status {
            RequirementOutcome::Satisfied => {
                if assessed.evidence_ids.is_empty() {
                    invalid_citations.push(format!(
                        "{}: satisfied without any cited observation ID",
                        req.id
                    ));
                }
            }
            RequirementOutcome::Unmet => {
                let why = if assessed.rationale.trim().is_empty() {
                    req.description.clone()
                } else {
                    assessed.rationale.clone()
                };
                unmet_reasons.push(format!("[{}] {}", req.id, why));
            }
            RequirementOutcome::Unknown => {
                let why = if assessed.rationale.trim().is_empty() {
                    format!("Status unknown for {}", req.description)
                } else {
                    assessed.rationale.clone()
                };
                unmet_reasons.push(format!("[{}] {}", req.id, why));
            }
        }
    }

    if !unmet_reasons.is_empty() {
        return AssessmentValidation::Incomplete { unmet_reasons };
    }
    if !missing_requirement_ids.is_empty() || !invalid_citations.is_empty() {
        return AssessmentValidation::NeedsCorrection {
            missing_requirement_ids,
            invalid_citations,
        };
    }
    AssessmentValidation::VerifiedComplete
}

// =============================================================================
// 3. COMPACT STEP LEDGER & SAFE 5-SECTION CONTEXT COMPACTION
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitedFact {
    pub fact: String,
    pub evidence_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepLedgerEntry {
    pub step: u32,
    pub state_summary: String,
    #[serde(default)]
    pub facts: Vec<CitedFact>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionArchiveEntry {
    pub handoff_seq: u32,
    pub archived_at_ms: u64,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionHandoff {
    pub seq: u32,
    pub objective_and_constraints: String,
    pub verified_progress: Vec<String>,
    pub working_state: String,
    pub unresolved_exact_values: Vec<String>,
    pub remaining_work_and_failures: Vec<String>,
    pub archived_note_count: usize,
}

impl CompactionHandoff {
    pub fn render_prompt_block(&self) -> String {
        let mut out = format!(
            "Compacted History Handoff (#{}, {} archived notes — inspect via `history.page N`):\n",
            self.seq, self.archived_note_count
        );
        out.push_str(&format!(
            "  1. Objective & Constraints: {}\n",
            self.objective_and_constraints
        ));
        if !self.verified_progress.is_empty() {
            out.push_str("  2. Verified Progress:\n");
            for p in self.verified_progress.iter().take(6) {
                out.push_str(&format!("     - {p}\n"));
            }
        }
        out.push_str(&format!("  3. Working State: {}\n", self.working_state));
        if !self.unresolved_exact_values.is_empty() {
            out.push_str("  4. Exact Preserved Values:\n");
            for v in self.unresolved_exact_values.iter().take(6) {
                out.push_str(&format!("     - {v}\n"));
            }
        }
        if !self.remaining_work_and_failures.is_empty() {
            out.push_str("  5. Remaining Work & Failed Approaches:\n");
            for r in self.remaining_work_and_failures.iter().take(4) {
                out.push_str(&format!("     - {r}\n"));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CompactionConfig {
    pub max_live_notes: usize,
    pub max_live_note_bytes: usize,
    pub keep_recent_notes: usize,
    pub page_chars: usize,
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            max_live_notes: 40,
            max_live_note_bytes: 24 * 1024,
            keep_recent_notes: 8,
            page_chars: 6_000,
        }
    }
}

pub struct ContextCompactor;

impl ContextCompactor {
    /// Checks whether `scratchpad_notes` exceeds compaction thresholds. When triggered:
    /// - Archives raw older non-guidance notes into `archive` first (zero silent data loss).
    /// - Preserves ALL `User guidance:` and `[RECONCILED]` notes verbatim in `scratchpad_notes`.
    /// - Preserves the most recent `keep_recent_notes` notes intact.
    /// - Builds a deterministic 5-section `CompactionHandoff` preserving exact cited ledger facts.
    #[allow(clippy::too_many_arguments)]
    pub fn maybe_compact(
        goal: &str,
        working_state: &str,
        scratchpad_notes: &mut Vec<String>,
        step_ledger: &[StepLedgerEntry],
        evidence_log: &[ObservationEvidence],
        archive: &mut Vec<CompactionArchiveEntry>,
        failed_approaches: &[String],
        cfg: CompactionConfig,
        now_ms: u64,
    ) -> Option<CompactionHandoff> {
        let total_bytes: usize = scratchpad_notes.iter().map(|s| s.len()).sum();
        if scratchpad_notes.len() <= cfg.max_live_notes && total_bytes <= cfg.max_live_note_bytes {
            return None;
        }

        let mut pinned_notes = Vec::new();
        let mut compactable = Vec::new();
        for note in scratchpad_notes.drain(..) {
            if note.starts_with("User guidance:") || note.starts_with("[RECONCILED]") {
                pinned_notes.push(note);
            } else {
                compactable.push(note);
            }
        }
        if compactable.len() <= cfg.keep_recent_notes {
            *scratchpad_notes = pinned_notes;
            scratchpad_notes.extend(compactable);
            return None;
        }

        let split_at = compactable.len().saturating_sub(cfg.keep_recent_notes);
        let to_archive: Vec<String> = compactable.drain(..split_at).collect();
        let seq = (archive.len() as u32) + 1;
        let archived_count = to_archive.len();
        archive.push(CompactionArchiveEntry {
            handoff_seq: seq,
            archived_at_ms: now_ms,
            notes: to_archive,
        });

        let mut restored = pinned_notes;
        restored.extend(compactable);
        *scratchpad_notes = restored;

        let mut verified_progress: Vec<String> = evidence_log
            .iter()
            .filter(|e| e.eligible_for_citation)
            .rev()
            .take(8)
            .map(|e| format!("[{}] {}", e.id, e.summary))
            .collect();
        verified_progress.reverse();

        let mut unresolved_exact_values: Vec<String> = step_ledger
            .iter()
            .flat_map(|e| {
                e.facts
                    .iter()
                    .map(|f| format!("{} (cite: {})", f.fact, f.evidence_id))
            })
            .rev()
            .take(8)
            .collect();
        unresolved_exact_values.reverse();

        let total_archived_notes: usize = archive.iter().map(|a| a.notes.len()).sum();
        let _ = archived_count;
        Some(CompactionHandoff {
            seq,
            objective_and_constraints: goal.to_string(),
            verified_progress,
            working_state: working_state.to_string(),
            unresolved_exact_values,
            remaining_work_and_failures: failed_approaches.to_vec(),
            archived_note_count: total_archived_notes,
        })
    }
}

/// Returns a 1-indexed read-only page (`page_chars` wide) of archived notes, tagged
/// `HISTORICAL_READ_ONLY` so the model knows it cannot cite archived history as fresh proof.
pub fn read_archived_history_page(
    archive: &[CompactionArchiveEntry],
    page_1_indexed: usize,
    page_chars: usize,
) -> (String, usize) {
    let mut flat = String::new();
    for entry in archive {
        for note in &entry.notes {
            if !flat.is_empty() {
                flat.push('\n');
            }
            flat.push_str(note);
        }
    }
    if flat.is_empty() {
        return (
            "[HISTORICAL_READ_ONLY] Archive is empty (no compacted notes yet).".into(),
            0,
        );
    }
    let width = page_chars.max(256);
    let chars: Vec<char> = flat.chars().collect();
    let total_pages = chars.len().div_ceil(width);
    let page = page_1_indexed.clamp(1, total_pages);
    let start = (page - 1) * width;
    let end = (start + width).min(chars.len());
    let slice: String = chars[start..end].iter().collect();
    (
        format!(
            "[HISTORICAL_READ_ONLY page {page}/{total_pages} — history only, cannot be cited as fresh completion evidence]\n{slice}"
        ),
        total_pages,
    )
}

// =============================================================================
// 4. SKILL-BUNDLED PLANNING & VERIFICATION CHECKLISTS
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillKind {
    Planning,
    Execution,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionSkill {
    pub name: String,
    pub description: String,
    pub kind: SkillKind,
    pub triggers: Vec<String>,
    pub planning_guidance: String,
    pub execution_guidance: String,
    pub verification_items: Vec<String>,
}

pub struct SkillLibrary {
    skills: Vec<MissionSkill>,
}

impl SkillLibrary {
    pub fn with_builtins_and_dir(dir: Option<&Path>) -> Self {
        let mut skills = Self::builtin_skills();
        if let Some(root) = dir
            && let Ok(entries) = std::fs::read_dir(root)
        {
            for entry in entries.flatten() {
                let candidate = entry.path().join("SKILL.md");
                if candidate.is_file()
                    && let Ok(raw) = std::fs::read_to_string(&candidate)
                    && let Some(parsed) = parse_skill_markdown(&raw)
                {
                    if let Some(existing) = skills.iter_mut().find(|s| s.name == parsed.name) {
                        *existing = parsed;
                    } else {
                        skills.push(parsed);
                    }
                }
            }
        }
        Self { skills }
    }

    pub fn builtin_skills() -> Vec<MissionSkill> {
        vec![
            MissionSkill {
                name: "chat-history-collection".into(),
                description: "Find a Discord/Slack server and channel, collect verbatim messages, and save them cleanly."
                    .into(),
                kind: SkillKind::Planning,
                triggers: vec![
                    "discord".into(),
                    "slack".into(),
                    "messages".into(),
                    "channel".into(),
                    "last 5 days".into(),
                    "past 5 days".into(),
                    "chat".into(),
                    "record all the text".into(),
                    "record all text".into(),
                ],
                planning_guidance: "Navigate to the requested server and channel first, then work monotonically upward from newest to oldest. Record each visible screen via drag-select + Cmd+C + clipboard.collect or memory.note before scrolling up, and never scroll back down mid-collection.".into(),
                execution_guidance: "Use normalized 0..1000 coordinates when ax_count=0. After collecting each screen, record dates and key facts with `step.record`, then save via `file.write_desktop` when asked to save to a file.".into(),
                verification_items: vec![
                    "Collected chat text is non-empty and captured verbatim rather than skipped."
                        .into(),
                ],
            },
            MissionSkill {
                name: "desktop-file-save".into(),
                description: "Write collected plain-text output cleanly to a verified file on ~/Desktop.".into(),
                kind: SkillKind::Execution,
                triggers: vec![
                    "desktop".into(),
                    "textedit".into(),
                    ".txt".into(),
                    "save to desktop".into(),
                    "save it to a file".into(),
                    "save to a file".into(),
                    "save to file".into(),
                ],
                planning_guidance: "Finish all collection steps BEFORE invoking `file.write_desktop`."
                    .into(),
                execution_guidance: "Use `file.write_desktop \"exact_name.txt\"` instead of fragile macOS Save sheets.".into(),
                verification_items: vec![
                    "The requested output file was written to ~/Desktop with non-zero bytes."
                        .into(),
                ],
            },
            MissionSkill {
                name: "browser-email-hunt".into(),
                description: "Locate and read a specific email inside a web browser.".into(),
                kind: SkillKind::Planning,
                triggers: vec![
                    "hunt for".into(),
                    "specific email".into(),
                    "find the email".into(),
                    "find an email".into(),
                    "search my email".into(),
                    "through a browser".into(),
                ],
                planning_guidance: "Bring the browser forward with `open_app` (or `open_url`), focus the inbox search box, search for exact keywords/sender, open the matching thread, and capture exact subject, sender, date, and body via `memory.note` and `step.record`.".into(),
                execution_guidance: "Never click Send, Delete, or Archive when hunting for an email. If login or 2FA appears, emit `human.gate`.".into(),
                verification_items: vec![
                    "The target email was opened and its key details were recorded from the visible thread."
                        .into(),
                ],
            },
            MissionSkill {
                name: "cloud-server-admin".into(),
                description: "Inspect and safely update a cloud server or DigitalOcean droplet with confirmation.".into(),
                kind: SkillKind::Planning,
                triggers: vec![
                    "digital ocean".into(),
                    "digitalocean".into(),
                    "droplet".into(),
                    "update a server".into(),
                    "update the server".into(),
                    "update my server".into(),
                ],
                planning_guidance: "Open the cloud dashboard in the browser, navigate to the exact target server/droplet, verify its current region/status/settings, pause for confirmation before applying any destructive or live server update, and verify the post-update state.".into(),
                execution_guidance: "Always let Slipstream's confirmation gate approve server restarts, resizes, rebuilds, firewall changes, or billing changes. Never attempt to bypass 2FA or CAPTCHAs — emit `human.gate`.".into(),
                verification_items: vec![
                    "The target server update status was verified after approval."
                        .into(),
                ],
            },
            MissionSkill {
                name: "research-and-idle-game".into(),
                description: "Research optimal strategy in Discord/chat, then play and optimize a desktop idle game.".into(),
                kind: SkillKind::Planning,
                triggers: vec![
                    "idle game".into(),
                    "researching strategy".into(),
                    "research strategy".into(),
                    "after researching".into(),
                ],
                planning_guidance: "Phase 1: Open Discord (or the research app), read the strategy channel, and store the build/upgrade priorities with `memory.note`. Phase 2: Switch to the desktop idle game with `open_app`, execute fast click/upgrade batches paired with `wait_settle`, and keep applying the researched strategy.".into(),
                execution_guidance: "Batch 4 to 8 fast clicks/upgrades per turn with `wait_settle 350` so System-1/native actuation runs at peak speed without extra cloud round-trips.".into(),
                verification_items: vec![
                    "Strategy notes were captured before playing and measurable progress occurred in the game."
                        .into(),
                ],
            },
            MissionSkill {
                name: "creative-image-editor".into(),
                description: "Operate Photoshop or an open-source image/canvas editor to create and export an image.".into(),
                kind: SkillKind::Execution,
                triggers: vec![
                    "photoshop".into(),
                    "gimp".into(),
                    "krita".into(),
                    "photopea".into(),
                    "pixelmator".into(),
                    "create an image".into(),
                    "draw an image".into(),
                    "make an image".into(),
                ],
                planning_guidance: "Open the image editor, select the required brush/shape/fill/text tools, draw on the canvas using precise normalized `drag X1,Y1 X2,Y2` and `click X,Y` sequences, verify the rendered canvas visually, and save/export the image file.".into(),
                execution_guidance: "Use multi-stroke `drag` batches for shapes and compositions, verify canvas changes between batches, and check the exported image file before finishing.".into(),
                verification_items: vec![
                    "The created image was drawn on the canvas and saved/exported to disk."
                        .into(),
                ],
            },
            MissionSkill {
                name: "spreadsheet-ledger-entry".into(),
                description: "Extract structured rows across tabs/apps and bulk-paste TSV.".into(),
                kind: SkillKind::Planning,
                triggers: vec![
                    "spreadsheet".into(),
                    "numbers".into(),
                    "excel".into(),
                    "sheets".into(),
                    "bills".into(),
                    "invoices".into(),
                ],
                planning_guidance: "Accumulate unique rows with `memory.row`, then inject the full table once via `paste_ledger_tsv`.".into(),
                execution_guidance: "Keep tab-separated columns aligned with the header row.".into(),
                verification_items: vec![
                    "All deduplicated rows were recorded and pasted into the target sheet.".into(),
                ],
            },
            MissionSkill {
                name: "outreach-dedup".into(),
                description: "Atomically deduplicate multi-recipient outreach across restarts.".into(),
                kind: SkillKind::Execution,
                triggers: vec![
                    "outreach".into(),
                    "prospects".into(),
                    "leads".into(),
                    "email them".into(),
                ],
                planning_guidance: "Claim each entity with `ledger.claim` before composing or sending.".into(),
                execution_guidance: "Stop immediately on CAPTCHA, 2FA, or unverified recipient drift."
                    .into(),
                verification_items: vec![
                    "Zero unconfirmed in-flight outreach claims remain unresolved.".into(),
                ],
            },
        ]
    }

    pub fn match_for_goal(&self, goal: &str) -> Vec<MissionSkill> {
        let low = goal.to_ascii_lowercase();
        self.skills
            .iter()
            .filter(|s| s.triggers.iter().any(|t| low.contains(t)))
            .cloned()
            .collect()
    }

    pub fn digest_for_skills(skills: &[MissionSkill]) -> String {
        let mut h = Sha256::new();
        for s in skills {
            h.update(s.name.as_bytes());
            h.update(b":");
            h.update(s.planning_guidance.as_bytes());
            h.update(b":");
            for v in &s.verification_items {
                h.update(v.as_bytes());
                h.update(b";");
            }
        }
        let d = h.finalize();
        format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])
    }
}

/// Parses a `SKILL.md` document with YAML-like frontmatter and `## Planning` / `## Execution` /
/// `## Verification` Markdown sections.
pub fn parse_skill_markdown(raw: &str) -> Option<MissionSkill> {
    let trimmed = raw.trim_start();
    let rest = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))?;
    let (fm, body) = rest
        .split_once("\n---\n")
        .or_else(|| rest.split_once("\r\n---\r\n"))?;

    let mut name = String::new();
    let mut description = String::new();
    let mut kind = SkillKind::Execution;
    let mut triggers = Vec::new();

    for line in fm.lines() {
        let l = line.trim();
        if let Some(v) = l.strip_prefix("name:") {
            name = v.trim().trim_matches(['"', '\'']).to_string();
        } else if let Some(v) = l.strip_prefix("description:") {
            description = v.trim().trim_matches(['"', '\'']).to_string();
        } else if let Some(v) = l.strip_prefix("kind:") {
            if v.trim().eq_ignore_ascii_case("planning") {
                kind = SkillKind::Planning;
            }
        } else if let Some(v) = l.strip_prefix("triggers:") {
            let inner = v.trim().trim_start_matches('[').trim_end_matches(']');
            for part in inner.split(',') {
                let p = part.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
                if !p.is_empty() {
                    triggers.push(p);
                }
            }
        }
    }
    if name.is_empty() {
        return None;
    }

    let mut section = "execution";
    let mut planning_lines = Vec::new();
    let mut exec_lines = Vec::new();
    let mut verification_items = Vec::new();

    for line in body.lines() {
        let l = line.trim();
        if let Some(h) = l.strip_prefix("## ") {
            let hl = h.trim().to_ascii_lowercase();
            if hl.starts_with("planning") {
                section = "planning";
            } else if hl.starts_with("verification") {
                section = "verification";
            } else {
                section = "execution";
            }
            continue;
        }
        if l.is_empty() {
            continue;
        }
        match section {
            "planning" => planning_lines.push(l.to_string()),
            "verification" => {
                let item = l.trim_start_matches(['-', '*', '•']).trim().to_string();
                if !item.is_empty() {
                    verification_items.push(item);
                }
            }
            _ => exec_lines.push(l.to_string()),
        }
    }

    Some(MissionSkill {
        name,
        description,
        kind,
        triggers,
        planning_guidance: planning_lines.join(" "),
        execution_guidance: exec_lines.join(" "),
        verification_items,
    })
}

// =============================================================================
// 5. CRASH RECONCILIATION & CONFIG FINGERPRINT LOCK ON RESUME
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionConfigFingerprint {
    #[serde(default)]
    pub settings_revision: Option<uuid::Uuid>,
    pub envelope: String,
    pub active_provider: String,
    pub model_id: String,
    pub target_scope: String,
    pub operating_mode: String,
    pub skills_digest: String,
    #[serde(default)]
    pub initial_display_dims: Option<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeReconciliationVerdict {
    ExactMatch,
    ReconciledWithNotice { notes: Vec<String> },
    ConfigMismatchRefused { reason: String },
}

pub fn reconcile_resume_state(
    stored: &MissionConfigFingerprint,
    current: &MissionConfigFingerprint,
    live_active_app: Option<&str>,
    live_display_dims: Option<(u32, u32)>,
) -> ResumeReconciliationVerdict {
    if !stored.envelope.eq_ignore_ascii_case(&current.envelope)
        || !stored
            .active_provider
            .eq_ignore_ascii_case(&current.active_provider)
        || stored.model_id != current.model_id
    {
        return ResumeReconciliationVerdict::ConfigMismatchRefused {
            reason: format!(
                "Refused silent resume: mission started with {}/{}/{} but current config is {}/{}/{}. Restore the original model settings or start a new mission.",
                stored.envelope,
                stored.active_provider,
                stored.model_id,
                current.envelope,
                current.active_provider,
                current.model_id
            ),
        };
    }
    if stored.settings_revision.is_some() && stored.settings_revision != current.settings_revision {
        return ResumeReconciliationVerdict::ConfigMismatchRefused {
            reason: "Refused silent resume. The model settings changed. Check Models and start a new task.".into(),
        };
    }
    if !stored
        .operating_mode
        .eq_ignore_ascii_case(&current.operating_mode)
    {
        return ResumeReconciliationVerdict::ConfigMismatchRefused {
            reason: format!(
                "Refused silent resume: operating mode changed ({} -> {}).",
                stored.operating_mode, current.operating_mode
            ),
        };
    }

    let mut notes = Vec::new();
    if let (Some(init_dims), Some(cur_dims)) = (stored.initial_display_dims, live_display_dims)
        && init_dims != cur_dims
    {
        notes.push(format!(
            "Display geometry changed across restart ({:?} -> {:?}); stale pre-restart coordinates cleared.",
            init_dims, cur_dims
        ));
    }
    if let Some(live_app) = live_active_app
        && !stored.target_scope.eq_ignore_ascii_case("Whole screen")
        && !stored.target_scope.eq_ignore_ascii_case("Current window")
        && !stored.target_scope.eq_ignore_ascii_case(live_app)
    {
        notes.push(format!(
            "Foreground app on resume is \"{live_app}\" instead of \"{}\"; re-verify target before acting.",
            stored.target_scope
        ));
    }
    if notes.is_empty() {
        ResumeReconciliationVerdict::ExactMatch
    } else {
        ResumeReconciliationVerdict::ReconciledWithNotice { notes }
    }
}

// =============================================================================
// 6. CONSERVATIVE JSON STRING-CONTAINER ARGUMENT REPAIR (NOCA argument_repair)
// =============================================================================

fn parse_strict_json_container(text: &str) -> Option<Value> {
    // Reject NaN/Infinity literals and duplicate object keys conservatively.
    let val: Value = serde_json::from_str(text).ok()?;
    if !matches!(val, Value::Object(_) | Value::Array(_)) {
        return None;
    }
    if has_duplicate_object_keys_in_raw_json(text) {
        return None;
    }
    Some(val)
}

fn has_duplicate_object_keys_in_raw_json(raw: &str) -> bool {
    struct NoDupVisitor;
    impl<'de> serde::de::Visitor<'de> for NoDupVisitor {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("valid JSON with unique keys")
        }
        fn visit_bool<E>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<(), E> {
            if v.is_finite() {
                Ok(())
            } else {
                Err(E::custom("non-finite float"))
            }
        }
        fn visit_str<E>(self, _: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_none<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
            while seq.next_element_seed(NoDupSeed)?.is_some() {}
            Ok(())
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            let mut seen = HashSet::new();
            while let Some(k) = map.next_key::<String>()? {
                if !seen.insert(k) {
                    return Err(serde::de::Error::custom("duplicate key"));
                }
                map.next_value_seed(NoDupSeed)?;
            }
            Ok(())
        }
    }
    struct NoDupSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for NoDupSeed {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            d.deserialize_any(NoDupVisitor)
        }
    }
    use serde::de::DeserializeSeed;
    let mut de = serde_json::Deserializer::from_str(raw);
    NoDupSeed.deserialize(&mut de).is_err()
}

fn resolve_schema_options<'a>(
    forms: &[&'a Value],
    defs: &'a Map<String, Value>,
) -> Vec<(Vec<&'a str>, &'a Map<String, Value>)> {
    let mut pending: Vec<&'a Value> = forms.to_vec();
    let mut options = Vec::new();
    for _ in 0..128 {
        let Some(form) = pending.pop() else {
            return options;
        };
        let Some(obj) = form.as_object() else {
            return Vec::new();
        };
        if let Some(ref_val) = obj.get("$ref").and_then(Value::as_str) {
            let Some(def_name) = ref_val.strip_prefix("#/$defs/") else {
                return Vec::new();
            };
            let Some(target) = defs.get(def_name) else {
                return Vec::new();
            };
            pending.push(target);
        } else if let Some(branches) = obj
            .get("anyOf")
            .or_else(|| obj.get("oneOf"))
            .and_then(Value::as_array)
        {
            if branches.is_empty() {
                return Vec::new();
            }
            for b in branches {
                pending.push(b);
            }
        } else {
            let kinds: Vec<&str> = match obj.get("type") {
                Some(Value::String(s)) => vec![s.as_str()],
                Some(Value::Array(arr)) => arr.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            if kinds.is_empty() {
                return Vec::new();
            }
            options.push((kinds, obj));
        }
    }
    Vec::new()
}

/// Conservatively decodes JSON containers (`{...}` or `[...]`) that a tool-calling model emitted
/// as escaped strings, ONLY when the JSON Schema expects an object/array and does NOT accept
/// `string`. Rejects duplicate keys and non-finite floats; bounds depth to `<= 24`.
pub fn repair_json_string_containers(args: Value, schema: &Value) -> (Value, Vec<String>) {
    let root = match &args {
        Value::String(s) => match parse_strict_json_container(s) {
            Some(v @ Value::Object(_)) => v,
            _ => return (args, Vec::new()),
        },
        Value::Object(_) => args.clone(),
        _ => return (args, Vec::new()),
    };

    let empty_defs = Map::new();
    let defs = schema
        .as_object()
        .and_then(|o| o.get("$defs"))
        .and_then(Value::as_object)
        .unwrap_or(&empty_defs);

    let mut repaired = Vec::new();

    fn decode(
        mut value: Value,
        forms: &[&Value],
        defs: &Map<String, Value>,
        path: &str,
        depth: usize,
        repaired: &mut Vec<String>,
    ) -> Value {
        if depth > 24 || forms.is_empty() {
            return value;
        }
        let options = resolve_schema_options(forms, defs);
        if options.is_empty() {
            return value;
        }
        if let Value::String(ref s) = value {
            let first = s.trim_start().as_bytes().first().copied();
            let expected = match first {
                Some(b'{') => Some("object"),
                Some(b'[') => Some("array"),
                _ => None,
            };
            if let Some(exp) = expected
                && !options.iter().any(|(kinds, _)| kinds.contains(&"string"))
                && options.iter().any(|(kinds, _)| kinds.contains(&exp))
                && let Some(parsed) = parse_strict_json_container(s)
            {
                let kind_matches = matches!(
                    (&parsed, exp),
                    (Value::Object(_), "object") | (Value::Array(_), "array")
                );
                if kind_matches {
                    value = parsed;
                    repaired.push(path.to_string());
                }
            }
        }
        match value {
            Value::Array(items) => {
                let arrays: Vec<&Map<String, Value>> = options
                    .iter()
                    .filter(|(kinds, _)| kinds.contains(&"array"))
                    .map(|(_, obj)| *obj)
                    .collect();
                if arrays.is_empty() || arrays.iter().any(|a| a.contains_key("prefixItems")) {
                    return Value::Array(items);
                }
                let item_schemas: Vec<&Value> =
                    arrays.iter().filter_map(|a| a.get("items")).collect();
                if item_schemas.is_empty() {
                    return Value::Array(items);
                }
                Value::Array(
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(i, item)| {
                            decode(
                                item,
                                &item_schemas,
                                defs,
                                &format!("{path}[{i}]"),
                                depth + 1,
                                repaired,
                            )
                        })
                        .collect(),
                )
            }
            Value::Object(map) => {
                let objects: Vec<&Map<String, Value>> = options
                    .iter()
                    .filter(|(kinds, _)| kinds.contains(&"object"))
                    .map(|(_, obj)| *obj)
                    .collect();
                let mut out = Map::with_capacity(map.len());
                for (name, item) in map {
                    let mut fields = Vec::new();
                    let mut open_branch = false;
                    for obj in &objects {
                        if let Some(prop) = obj
                            .get("properties")
                            .and_then(Value::as_object)
                            .and_then(|p| p.get(&name))
                        {
                            fields.push(prop);
                        } else if obj.get("additionalProperties") != Some(&Value::Bool(false))
                            || obj.contains_key("patternProperties")
                        {
                            open_branch = true;
                            break;
                        }
                    }
                    if !open_branch && !fields.is_empty() {
                        let next = decode(
                            item,
                            &fields,
                            defs,
                            &format!("{path}.{name}"),
                            depth + 1,
                            repaired,
                        );
                        out.insert(name, next);
                    } else {
                        out.insert(name, item);
                    }
                }
                Value::Object(out)
            }
            other => other,
        }
    }

    let fixed = decode(root, &[schema], defs, "$", 0, &mut repaired);
    if repaired.is_empty() {
        (args, repaired)
    } else {
        (fixed, repaired)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_freshness_rejects_generation_and_app_drift_but_tolerates_minor_jitter() {
        let base = ObservationStateHeader::mint(
            1,
            10,
            3,
            "Discord",
            "product-feedback",
            None,
            (1920, 1080),
            Some(RectPx {
                x: 100,
                y: 80,
                width: 1200,
                height: 800,
            }),
            "dig1",
            1_000,
        );
        let live_same = ObservationStateHeader {
            state_id: "obs_0002_abc".into(),
            ax_digest_sha256: "dig2".into(),
            window_rect: Some(RectPx {
                x: 104,
                y: 82,
                width: 1200,
                height: 800,
            }),
            ..base.clone()
        };
        assert!(
            PreflightFreshnessGuard::check_actionable(&base, &live_same, 5_000, true)
                .is_actionable()
        );

        let live_gen_bumped = ObservationStateHeader {
            root_generation: 11,
            ..live_same.clone()
        };
        assert!(matches!(
            PreflightFreshnessGuard::check_actionable(&base, &live_gen_bumped, 5_000, true),
            ActionabilityVerdict::Stale { .. }
        ));

        // Expired TTL fails closed
        assert!(matches!(
            PreflightFreshnessGuard::check_actionable(&base, &live_same, 25_000, true),
            ActionabilityVerdict::Stale { .. }
        ));
    }

    #[test]
    fn date_extraction_and_cutoff_gate_block_premature_discord_finish() {
        let dates = extract_iso_dates_from_text(
            "December 23, 2026 — Quanz: hi | Dec 19, 2026 | 2026-12-18 | 12/20/2026",
        );
        assert_eq!(
            dates,
            vec!["2026-12-18", "2026-12-19", "2026-12-20", "2026-12-23"]
        );

        let lib = SkillLibrary::with_builtins_and_dir(None);
        let goal =
            "Collect all Discord messages from the last 5 days and save to Desktop as orb.txt";
        let skills = lib.match_for_goal(goal);
        let reqs = extract_goal_requirements(goal, Some("2026-12-24"), &skills);
        assert!(reqs.iter().any(|r| matches!(
            &r.kind,
            RequirementKind::DateCutoffReached { cutoff_ymd, days: 5 } if cutoff_ymd == "2026-12-19"
        )));

        // Only Dec 23 observed -> must NOT pass completion gate!
        let ev_early = vec![
            ObservationEvidence {
                id: "obs_0001".into(),
                step: 1,
                kind: EvidenceKind::ClipboardCollect,
                active_app: "Discord".into(),
                summary: "Collected Dec 23 messages".into(),
                observed_dates_ymd: vec!["2026-12-23".into()],
                artifact_path: None,
                artifact_sha256: None,
                byte_count: Some(420),
                eligible_for_citation: true,
                created_at_ms: 100,
            },
            ObservationEvidence {
                id: "obs_0002".into(),
                step: 2,
                kind: EvidenceKind::FileWriteDesktop,
                active_app: "Discord".into(),
                summary: "Saved ~/Desktop/orb.txt".into(),
                observed_dates_ymd: Vec::new(),
                artifact_path: Some("/Users/test/Desktop/orb.txt".into()),
                artifact_sha256: None,
                byte_count: Some(420),
                eligible_for_citation: true,
                created_at_ms: 200,
            },
        ];
        let a1 = build_deterministic_assessment(&reqs, &ev_early, "Done");
        assert!(matches!(
            validate_completion_assessment(&reqs, &ev_early, &a1),
            AssessmentValidation::Incomplete { .. }
        ));

        // Now Dec 18 is observed -> passes!
        let mut ev_complete = ev_early;
        ev_complete.push(ObservationEvidence {
            id: "obs_0003".into(),
            step: 3,
            kind: EvidenceKind::ClipboardCollect,
            active_app: "Discord".into(),
            summary: "Collected Dec 18 messages".into(),
            observed_dates_ymd: vec!["2026-12-18".into()],
            artifact_path: None,
            artifact_sha256: None,
            byte_count: Some(310),
            eligible_for_citation: true,
            created_at_ms: 300,
        });
        let a2 = build_deterministic_assessment(&reqs, &ev_complete, "Done");
        assert_eq!(
            validate_completion_assessment(&reqs, &ev_complete, &a2),
            AssessmentValidation::VerifiedComplete
        );
    }

    #[test]
    fn screenshot_requirement_is_extracted_alongside_goal_and_verified_deterministically() {
        let goal = "Open my LinkedIn profile, add Volunteer Experience, save the entry, verify it appears correctly, and provide a screenshot of the finished result.";
        let reqs = extract_goal_requirements(goal, Some("2026-12-28"), &[]);
        assert!(
            reqs.iter()
                .any(|r| matches!(r.kind, RequirementKind::ScreenshotProvided)),
            "Expected ScreenshotProvided requirement for screenshot goal"
        );
        assert!(
            reqs.iter()
                .any(|r| matches!(r.kind, RequirementKind::GoalCompletion)),
            "Expected GoalCompletion alongside ScreenshotProvided so the primary task is still verified"
        );

        let obs_only = vec![ObservationEvidence {
            id: "obs_0001".into(),
            step: 1,
            kind: EvidenceKind::Observation,
            active_app: "Google Chrome".into(),
            summary: "Observed LinkedIn profile".into(),
            observed_dates_ymd: Vec::new(),
            artifact_path: None,
            artifact_sha256: None,
            byte_count: Some(120_000),
            eligible_for_citation: true,
            created_at_ms: 100,
        }];
        let unmet = build_deterministic_assessment(&reqs, &obs_only, "Saved and verified");
        assert!(matches!(
            validate_completion_assessment(&reqs, &obs_only, &unmet),
            AssessmentValidation::Incomplete { .. }
        ));

        let mut with_shot = obs_only;
        with_shot.push(ObservationEvidence {
            id: "ev_shot_0002".into(),
            step: 2,
            kind: EvidenceKind::ScreenshotSaved,
            active_app: "Google Chrome".into(),
            summary: "Saved finished screenshot to ~/Desktop/linkedin.png (84210 bytes)".into(),
            observed_dates_ymd: Vec::new(),
            artifact_path: Some("/Users/test/Desktop/linkedin.png".into()),
            artifact_sha256: Some("abc123".into()),
            byte_count: Some(84_210),
            eligible_for_citation: true,
            created_at_ms: 200,
        });
        let met = build_deterministic_assessment(&reqs, &with_shot, "Saved and verified");
        assert_eq!(
            validate_completion_assessment(&reqs, &with_shot, &met),
            AssessmentValidation::VerifiedComplete
        );
    }

    #[test]
    fn validator_rejects_fabricated_or_historical_readonly_citations() {
        let reqs = vec![RequirementItem {
            id: "req_1".into(),
            kind: RequirementKind::GoalCompletion,
            description: "Do X".into(),
        }];
        let ev = vec![ObservationEvidence {
            id: "hist_0001".into(),
            step: 1,
            kind: EvidenceKind::HistoricalReadOnly,
            active_app: "Discord".into(),
            summary: "Page 1".into(),
            observed_dates_ymd: Vec::new(),
            artifact_path: None,
            artifact_sha256: None,
            byte_count: None,
            eligible_for_citation: false,
            created_at_ms: 100,
        }];
        let bad = CompletionAssessment {
            conclusion: "Done".into(),
            requirements: vec![RequirementAssessment {
                requirement_id: "req_1".into(),
                status: RequirementOutcome::Satisfied,
                evidence_ids: vec!["hist_0001".into()],
                rationale: "Read from history".into(),
            }],
        };
        assert!(matches!(
            validate_completion_assessment(&reqs, &ev, &bad),
            AssessmentValidation::NeedsCorrection { .. }
        ));
    }

    #[test]
    fn compaction_preserves_guidance_archives_raw_notes_and_pages_readonly() {
        let mut notes = vec!["User guidance: include replies".to_string()];
        for i in 0..45 {
            notes.push(format!("Message block {i}: some verbatim text"));
        }
        let mut archive = Vec::new();
        let handoff = ContextCompactor::maybe_compact(
            "Collect Discord history",
            "On Dec 21",
            &mut notes,
            &[],
            &[],
            &mut archive,
            &[],
            CompactionConfig::default(),
            1234,
        )
        .expect("compaction should trigger");

        assert!(notes.iter().any(|n| n == "User guidance: include replies"));
        assert_eq!(notes.len(), 9); // 1 guidance + 8 recent
        assert_eq!(handoff.archived_note_count, 37);

        let (page, total) = read_archived_history_page(&archive, 1, 6000);
        assert!(total >= 1);
        assert!(page.starts_with("[HISTORICAL_READ_ONLY"));
        assert!(page.contains("Message block 0"));
    }

    #[test]
    fn conservative_json_argument_repair_matches_noca_invariants() {
        let schema = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "conclusion": { "type": "string" },
                "requirements": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "requirement_id": { "type": "string" },
                            "evidence_ids": { "type": "array", "items": { "type": "string" } }
                        }
                    }
                }
            }
        });
        let raw = serde_json::json!({
            "conclusion": "{\"keep_as_string\": true}",
            "requirements": "[{\"requirement_id\":\"req_1\",\"evidence_ids\":\"[\\\"obs_0001\\\"]\"}]"
        });
        let (fixed, paths) = repair_json_string_containers(raw, &schema);
        assert_eq!(
            paths,
            vec!["$.requirements", "$.requirements[0].evidence_ids"]
        );
        // String-typed field MUST remain untouched!
        assert_eq!(fixed["conclusion"], "{\"keep_as_string\": true}");
        assert_eq!(fixed["requirements"][0]["evidence_ids"][0], "obs_0001");

        // Duplicate keys inside stringified JSON MUST be refused!
        let dup_raw = serde_json::json!({
            "conclusion": "ok",
            "requirements": "[{\"requirement_id\":\"a\",\"requirement_id\":\"b\"}]"
        });
        let (_, dup_paths) = repair_json_string_containers(dup_raw, &schema);
        assert!(dup_paths.is_empty());
    }

    #[test]
    fn resume_config_lock_refuses_silent_model_switch() {
        let stored = MissionConfigFingerprint {
            settings_revision: Some(uuid::Uuid::new_v4()),
            envelope: "frontier".into(),
            active_provider: "openai".into(),
            model_id: "gpt-6.1-terra".into(),
            target_scope: "Discord".into(),
            operating_mode: "drive".into(),
            skills_digest: "abcd1234".into(),
            initial_display_dims: Some((1920, 1080)),
        };
        let changed_route = MissionConfigFingerprint {
            settings_revision: Some(uuid::Uuid::new_v4()),
            ..stored.clone()
        };
        assert!(matches!(
            reconcile_resume_state(&stored, &changed_route, None, None),
            ResumeReconciliationVerdict::ConfigMismatchRefused { .. }
        ));
        let changed_model = MissionConfigFingerprint {
            model_id: "claude-opus-5.5".into(),
            ..stored.clone()
        };
        assert!(matches!(
            reconcile_resume_state(&stored, &changed_model, Some("Discord"), Some((1920, 1080))),
            ResumeReconciliationVerdict::ConfigMismatchRefused { .. }
        ));
        assert!(matches!(
            reconcile_resume_state(&stored, &stored, Some("Safari"), Some((2560, 1440))),
            ResumeReconciliationVerdict::ReconciledWithNotice { notes } if notes.len() == 2
        ));
    }
}
