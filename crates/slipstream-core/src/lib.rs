pub mod caliber;
pub mod orchestrator;
pub mod platform;
pub mod reliability;
pub mod ring;
pub mod safety;
pub mod sovereignty;
pub mod store;

pub use caliber::{
    BudgetGateStatus, CaliberCard, SessionBudgetMeter, builtin_caliber_catalog,
    estimate_cloud_turn_cost_usd,
};
pub use orchestrator::{BurstObservation, BurstReport, Orchestrator, ReflexMemory, StepOutcome};
pub use platform::{
    ActuationFence, AxElement, BoundProcessIdentity, CapturedFrame, ClickConstraint,
    CommandWingBounds, DisplayBounds, ExecutionReceipt, FakePlatformBackend, HardwareDeliveryAuth,
    HardwarePreIntentCallback, HardwareReleaseSession, NoopHardwareReleaseSession, OperatingMode,
    PersistedMouseDragTuple, PersistedOsHold, PersistentHoldStore, PhysicalInterruptEvent,
    PlatformBackend, PlatformError, RectPx, WindowSummary, is_reserved_non_activatable_app_target,
    normalize_app_target_argument, validate_and_canonicalize_app_target, verified_click_point,
};
pub use reliability::{
    ActionabilityVerdict, AssessmentValidation, CitedFact, CompactionArchiveEntry,
    CompactionConfig, CompactionHandoff, CompletionAssessment, ContextCompactor,
    DEFAULT_OBSERVATION_TTL_MS, EvidenceKind, MissionConfigFingerprint, MissionSkill,
    ObservationEvidence, ObservationStateHeader, PreflightFreshnessGuard, RequirementAssessment,
    RequirementItem, RequirementKind, RequirementOutcome, ResumeReconciliationVerdict, SkillKind,
    SkillLibrary, StepLedgerEntry, build_deterministic_assessment, extract_goal_requirements,
    extract_iso_dates_from_text, parse_iso_ymd, parse_skill_markdown, read_archived_history_page,
    reconcile_resume_state, repair_json_string_containers, subtract_days_ymd, unix_days_to_ymd,
    validate_completion_assessment, ymd_to_unix_days,
};
pub use ring::{FrameRing, RingSlot, SampledFrame};
pub use safety::{
    ActionSignature, NoOpLoopBreaker, RecipientDestinationAnalysis, SafetyGate, SafetyVerdict,
    SystemOneSafetyScore, analyze_ax_element_recipient_evidence, analyze_raw_ax_recipient_evidence,
    analyze_recipient_destination_evidence, canonicalize_app_name_for_signature,
    canonicalize_chord_for_signature, canonicalize_key_token, classify_element_submission_family,
    classify_raw_label_risk_tag, element_has_messaging_submission_risk,
    element_is_editable_text_input, element_is_enter_to_send_composer,
    element_is_generic_or_unlabeled_text_input, extract_all_raw_recipient_entity_digests,
    extract_all_recipient_entity_digests, extract_ax_risk_tag,
    extract_recipient_destination_entity_digests, extract_recipient_entity_digest,
    find_already_open_window, focused_ax_element_matches_snapshot,
    has_ambiguous_actionable_overlap, hash_entity_claim_key, is_actionable_ax_role,
    label_indicates_multiple_recipients, label_indicates_multiple_recipients_raw,
    matching_ax_elements_at_norm_point, normalize_entity_claim_key, normalize_hotkey_chord,
    scrub_ax_label, scrub_ax_label_local_only,
};
pub use slipstream_compat::ReleasedReport;
pub use sovereignty::{
    CustomGatewayConfig, LOCALHOST_ADDRS, ParsedEndpoint, SovereigntyError, SovereigntyMode,
    is_private_or_tailscale, is_strict_loopback, sanitize_gateway_url,
};
pub use store::{OutboxEvent, SlipstreamStore, StoreError, TaskCheckpoint};
