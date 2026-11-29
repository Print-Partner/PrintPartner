//! The refusal codes MCP tools answer, and the one mapping from a
//! storage [`WriterFailure`] to an MCP result: the MCP counterpart of
//! `problem::writer_failure`. [`Code`] is the closed list `docs/mcp.md`
//! documents; a new write tool adds its codes here.
//!
//! A refused propose answers `{"error": detail, "code": code}` with
//! `isError`. A refused confirm answers `{"ok": false, "code": code,
//! "detail": detail}` and keeps the proposal pending, except for
//! `outcome_unknown`, which keeps the proposal visible but not confirmable.

use pp_services::mcp_domain::ToolInvocation;
use pp_storage::WriterFailure;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Code {
    /// Storage did not accept the request's API key.
    Unauthorized,
    /// Storage is busy, stopping or its queue is full. Nothing was written.
    Unavailable,
    /// The write may or may not have committed.
    OutcomeUnknown,
    /// A storage failure no caller can act on. Its cause is never sent.
    Internal,
    // propose_create_build
    BlankName,
    NameTooLong,
    BlankRequest,
    InvalidIdempotencyKey,
    NameTaken,
    OrdersModuleOff,
    ModuleSettingsInvalid,
    IdempotencyRecordInvalid,
    // propose_edit_plan_draft_parts
    ArgumentsRequired,
    NotFound,
    NotOpen,
    PartsRequired,
    InvalidEdit,
    PartNotFound,
    EditEmpty,
    InvalidDigest,
    DraftChanged,
    BaseChanged,
    AcceptedBaselineRequired,
    EditRefused,
    // get_build_planning_state, get_plan_draft, propose_set_build_source_roles,
    // propose_import_build_inputs
    InvalidPlanId,
    PlanNotFound,
    NoPlanningBrief,
    StalePlan,
    // propose_set_build_source_roles
    InvalidRoles,
    PlanningBriefInvalid,
    InvalidRoleAssignment,
    InvalidSourceRole,
    EvidenceNotFound,
    MultipleStructuralBases,
    // farm tools
    FarmModuleOff,
    // propose_assign_role_filament
    InvalidFilamentAssignment,
    SubstitutionUnconfirmed,
    CatalogFilamentNotFound,
    CatalogColorMismatch,
    CatalogNameMismatch,
    CatalogBrandMismatch,
    SpoolmanModuleOff,
    SpoolmanUnavailable,
    SpoolmanFilamentNotFound,
    SpoolmanColorMismatch,
    SpoolmanSpoolNotFound,
    // propose_import_build_inputs
    InvalidInputs,
    InvalidInput,
    InvalidEvidenceKind,
    InvalidUrl,
    SourceNotFound,
    DerivedEvidenceNotFound,
    // get_print_stats
    InvalidHours,
    // propose_rebuild_plan
    NoStructuralBase,
    UnresolvedSourceChoices,
    LayerConflict,
    NoStls,
    WouldWipe,
    IdempotencyConflict,
    // Plan history changes
    InvalidProposal,
    BuildArchived,
    SnapshotNotFound,
    SnapshotNotRestorable,
    SnapshotRestoreRefused,
    PrintedUnitsAffected,
    PrintRemaining,
    BuildLimitReached,
    InputsChanged,
    // source discovery & provenance
    SourceNotSynced,
    PathDenied,
    BinaryFileRefused,
    SnapshotUnavailable,
    CategoryNotFound,
}

impl Code {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Unavailable => "unavailable",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::Internal => "internal",
            Self::BlankName => "blank_name",
            Self::NameTooLong => "name_too_long",
            Self::BlankRequest => "blank_request",
            Self::InvalidIdempotencyKey => "invalid_idempotency_key",
            Self::NameTaken => "name_taken",
            Self::OrdersModuleOff => "orders_module_off",
            Self::ModuleSettingsInvalid => "module_settings_invalid",
            Self::IdempotencyRecordInvalid => "idempotency_record_invalid",
            Self::ArgumentsRequired => "arguments_required",
            Self::NotFound => "not_found",
            Self::NotOpen => "not_open",
            Self::PartsRequired => "parts_required",
            Self::InvalidEdit => "invalid_edit",
            Self::PartNotFound => "part_not_found",
            Self::EditEmpty => "edit_empty",
            Self::InvalidDigest => "invalid_digest",
            Self::DraftChanged => "draft_changed",
            Self::BaseChanged => "base_changed",
            Self::AcceptedBaselineRequired => "accepted_baseline_required",
            Self::EditRefused => "edit_refused",
            Self::InvalidPlanId => "invalid_plan_id",
            Self::PlanNotFound => "plan_not_found",
            Self::NoPlanningBrief => "no_planning_brief",
            Self::StalePlan => "stale_plan",
            Self::InvalidRoles => "invalid_roles",
            Self::PlanningBriefInvalid => "planning_brief_invalid",
            Self::InvalidRoleAssignment => "invalid_role_assignment",
            Self::InvalidSourceRole => "invalid_source_role",
            Self::EvidenceNotFound => "evidence_not_found",
            Self::MultipleStructuralBases => "multiple_structural_bases",
            Self::FarmModuleOff => "farm_module_off",
            Self::InvalidFilamentAssignment => "invalid_filament_assignment",
            Self::SubstitutionUnconfirmed => "substitution_unconfirmed",
            Self::CatalogFilamentNotFound => "catalog_filament_not_found",
            Self::CatalogColorMismatch => "catalog_color_mismatch",
            Self::CatalogNameMismatch => "catalog_name_mismatch",
            Self::CatalogBrandMismatch => "catalog_brand_mismatch",
            Self::SpoolmanModuleOff => "spoolman_module_off",
            Self::SpoolmanUnavailable => "spoolman_unavailable",
            Self::SpoolmanFilamentNotFound => "spoolman_filament_not_found",
            Self::SpoolmanColorMismatch => "spoolman_color_mismatch",
            Self::SpoolmanSpoolNotFound => "spoolman_spool_not_found",
            Self::InvalidInputs => "invalid_inputs",
            Self::InvalidInput => "invalid_input",
            Self::InvalidEvidenceKind => "invalid_evidence_kind",
            Self::InvalidUrl => "invalid_url",
            Self::SourceNotFound => "source_not_found",
            Self::DerivedEvidenceNotFound => "derived_evidence_not_found",
            Self::InvalidHours => "invalid_hours",
            Self::NoStructuralBase => "no_structural_base",
            Self::UnresolvedSourceChoices => "unresolved_source_choices",
            Self::LayerConflict => "layer_conflict",
            Self::NoStls => "no_stls",
            Self::WouldWipe => "would_wipe",
            Self::IdempotencyConflict => "idempotency_conflict",
            Self::InvalidProposal => "invalid_proposal",
            Self::BuildArchived => "build_archived",
            Self::SnapshotNotFound => "snapshot_not_found",
            Self::SnapshotNotRestorable => "snapshot_not_restorable",
            Self::SnapshotRestoreRefused => "snapshot_restore_refused",
            Self::PrintedUnitsAffected => "printed_units_affected",
            Self::PrintRemaining => "print_remaining",
            Self::BuildLimitReached => "build_limit_reached",
            Self::InputsChanged => "inputs_changed",
            Self::SourceNotSynced => "source_not_synced",
            Self::PathDenied => "path_denied",
            Self::BinaryFileRefused => "binary_file_refused",
            Self::SnapshotUnavailable => "snapshot_unavailable",
            Self::CategoryNotFound => "category_not_found",
        }
    }
}

/// A refusal: its code and a plain message for the assistant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Refusal {
    pub(super) code: Code,
    pub(super) detail: &'static str,
}

impl Refusal {
    pub(super) const fn new(code: Code, detail: &'static str) -> Self {
        Self { code, detail }
    }

    /// The text of a refused propose.
    pub(super) fn proposal(self) -> String {
        json!({ "error": self.detail, "code": self.code.as_str() }).to_string()
    }

    /// A refused propose, as the tool's invocation.
    pub(super) fn invocation(self) -> ToolInvocation {
        ToolInvocation {
            content: self.proposal(),
            proposed_action: None,
        }
    }

    /// The result of a refused confirm.
    pub(super) fn confirmation(self) -> Value {
        let mut result = json!({ "ok": false, "code": self.code.as_str(), "detail": self.detail });
        if self.code == Code::OutcomeUnknown {
            result["outcome_unknown"] = Value::Bool(true);
        }
        result
    }
}

/// The refusal for a failed read through a client that reports a full or
/// stopped writer queue as a plain message: `problem::writer_admission`
/// classifies it, as the HTTP routes do, so it answers `unavailable`.
pub(super) fn read_failure(error: anyhow::Error) -> Refusal {
    use crate::problem::{Admission, writer_admission};
    writer_failure(&match writer_admission(&error) {
        Some(Admission::Full) => WriterFailure::QueueFull,
        Some(Admission::Stopped) => WriterFailure::Stopped,
        None => WriterFailure::from(error),
    })
}

/// The refusal for a failure every write through the write seam shares.
/// `problem::WriterFailureKind` sorts the failure, once for HTTP and MCP;
/// this gives each of its rows the MCP answer.
pub(super) fn writer_failure(failure: &WriterFailure) -> Refusal {
    use crate::problem::WriterFailureKind as Kind;
    match Kind::of(failure) {
        Kind::Unauthenticated | Kind::OwnerMappingRequired => {
            Refusal::new(Code::Unauthorized, "The API key was not accepted.")
        }
        Kind::QueueFull | Kind::Busy | Kind::Stopped => Refusal::new(
            Code::Unavailable,
            "Storage is busy. Nothing was written; try again.",
        ),
        Kind::CommitUnknown => Refusal::new(
            Code::OutcomeUnknown,
            "The result is unknown. Check the Builds before proposing again.",
        ),
        Kind::Internal => Refusal::new(Code::Internal, "Storage failed. Nothing was written."),
    }
}
