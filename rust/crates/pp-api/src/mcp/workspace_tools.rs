//! Read-only workspace MCP tools ported from Node (GRE-2061):
//! `analyze_stl_mesh`, `check_hardware_interfaces`, `get_job_status`, and
//! `get_workflow_help`.

use super::{
    ProductMcp,
    reads::as_int,
    write_result::{Code, Refusal, writer_failure},
};
use crate::{jobs::job_credential, loopback::PresentedCredential, problem::Admission};
use pp_services::mcp_domain::ToolResult;
use pp_storage::{
    auth::AuthFailure,
    jobs::{
        JobAccessFailure, JobFailure, LegacyListFilter, LegacyProfileFilter, LegacyStatusFilter,
    },
    production::geometry::{GeometryLimits, MeshBounds, ParsedMesh, dimensions_um, mesh},
    read_model::views::js_trim,
    source_files::StlReadError,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::atomic::AtomicBool};

pub(super) const TOOLS: [&str; 4] = [
    "analyze_stl_mesh",
    "check_hardware_interfaces",
    "get_job_status",
    "get_workflow_help",
];

const MAX_INTERFACES: usize = 500;
const MAX_INTERFACE_NAME_BYTES: usize = 256;
const MAX_INTERFACE_VALUE_BYTES: usize = 1024;
const MAX_INTERFACE_BYTES: usize = 8192;
const MAX_CONFLICTS: usize = 500;
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
const INTERFACE_FIELDS: [&str; 5] = [
    "mounting_pattern",
    "connector",
    "voltage",
    "envelope",
    "clearance",
];
const VALID_JOB_STATUSES: [&str; 5] = ["pending", "running", "done", "error", "cancelled"];

const WORKFLOW_GUIDE: &str = "\
# Print Partner workflow

Print Partner organizes each Build as Sources -> Plan -> (Production <-> Checkoff). Sources and Plan define what to build. Production and Checkoff repeat until every required unit is verified. Use Library to manage reusable projects across Builds.

## Managing Builds

- Builds: Search, filter, and open a Build.
- Build picker: Switch the active Build from the sidebar. Archived Builds remain listed as templates.
- New Build: Create one from Builds or with propose_create_build.
- Build actions: Rename, Duplicate, Delete, and eligible Archive actions live on the Build.

## Prepare

### Library and Sources

Register GitHub repositories, local folders, or ZIP archives in Library and sync each Source. Attach Library Sources to a Build on its Sources tab. Syncing Library does not change an existing Build's accepted Plan on its own.

### Plan (Draft and Accept)

Plan changes save to a draft as you make them and survive a restart. The accepted Build does not change until you review and accept the draft (Review and accept in the UI, or propose_apply_plan_draft plus confirm_apply over MCP). Accept saves a snapshot of the replaced Plan when restorable, and History can restore a snapshot as a new draft without altering accepted records or printed progress. Existing Production and Checkoff records keep the accepted Plan revision and Required-unit IDs they were created with.

## Make

### Production (explicit Send)

Choose required units from the accepted Plan, assign printers, prepare plates, export to a slicer, and send sliced files (.gcode, .gco, .bgcode) to Moonraker or PrusaLink printers. Sending always requires an explicit user action: Upload only, or Upload and start print with confirmation. Print Partner never sends automatically when a page opens, a file is selected, or the app reloads. If a send outcome is unknown, reconcile it explicitly with It printed or It did not print instead of retrying blindly.

### Checkoff

Checkoff tracks printed and assembled Required units against the accepted Plan. Printer completion never marks units complete without review. Verify awaited printer checkoff links or record manual Checkoff bursts, and undo a burst from History when needed.

## MCP and shortcuts

- MCP read tools return current data. Mutating MCP tools stage proposals that take effect only after confirm_apply (or Apply in the UI).
- Self-hosted installations authenticate /api/v1, /api/v2, and /api/v1/mcp with an API key.
- Cmd/Ctrl+K opens the command palette, and ? opens Help.";

pub(super) fn describe(catalog: &mut Value) {
    let Some(tools) = catalog["tools"].as_array_mut() else {
        return;
    };
    for tool in tools {
        match tool["name"].as_str() {
            Some("get_workflow_help") => {
                tool["description"] = json!(
                    "Return the Print Partner workflow guide covering Sources, Draft/Accept Plan review, Checkoff, and explicit printer Send."
                );
            }
            Some("analyze_stl_mesh") => {
                tool["description"] = json!(
                    "Inspect an STL in a synchronized Source revision for dimensions, triangle count, watertightness, and mesh validity without modifying it."
                );
                tool["inputSchema"]["required"] = json!(["source_id", "path"]);
            }
            _ => {}
        }
    }
}

#[derive(Debug)]
enum MeshToolError {
    PathRequired,
    PathNotFound,
    SourceNotSynchronized,
    InvalidMesh,
    Storage(Refusal),
    Unavailable,
}

impl MeshToolError {
    fn into_result(self, path: &str) -> ToolResult {
        match self {
            Self::PathRequired => ToolResult::error(json!({ "error": "path required" })),
            Self::PathNotFound => ToolResult::error(json!({ "error": "STL path not found" })),
            Self::SourceNotSynchronized => {
                ToolResult::error(json!({ "error": "Source is not synchronized" }))
            }
            Self::InvalidMesh => ToolResult::error(json!({
                "path": path,
                "valid": false,
                "error": "STL mesh could not be parsed",
            })),
            Self::Storage(refusal) => ToolResult::error(json!({
                "error": refusal.detail,
                "code": refusal.code.as_str(),
            })),
            Self::Unavailable => {
                ToolResult::error(json!({ "error": "STL analysis is unavailable" }))
            }
        }
    }
}

#[derive(Debug)]
enum HardwareCheckError {
    InterfacesRequired,
    TooManyInterfaces,
    InterfaceNameTooLong,
    InterfaceValueTooLarge,
    InterfaceTooLarge,
    TooManyConflicts,
    OutputTooLarge,
}

impl HardwareCheckError {
    fn into_result(self) -> ToolResult {
        let message = match self {
            Self::InterfacesRequired => "interfaces required",
            Self::TooManyInterfaces => "Too many hardware interfaces to compare (max 500)",
            Self::InterfaceNameTooLong => {
                "Hardware interface name exceeds maximum length (max 256 bytes)"
            }
            Self::InterfaceValueTooLarge => {
                "Hardware interface field value exceeds maximum size (max 1024 bytes)"
            }
            Self::InterfaceTooLarge => {
                "Hardware interface object exceeds maximum size (max 8192 bytes)"
            }
            Self::TooManyConflicts => "Too many hardware interface conflicts to report (max 500)",
            Self::OutputTooLarge => {
                "Hardware interface comparison output exceeds maximum size (max 262144 bytes)"
            }
        };
        ToolResult::error(json!({ "error": message }))
    }
}

#[derive(Debug)]
enum JobStatusError {
    NotFound,
    Unauthorized,
    Unavailable,
    Internal,
}

impl JobStatusError {
    fn into_result(self) -> ToolResult {
        match self {
            Self::NotFound => ToolResult::error(json!({ "error": "Job not found" })),
            Self::Unauthorized => ToolResult::error(json!({
                "error": "The API key was not accepted.",
                "code": Code::Unauthorized.as_str(),
            })),
            Self::Unavailable => ToolResult::error(json!({
                "error": "Jobs service temporarily unavailable",
                "code": Code::Unavailable.as_str(),
            })),
            Self::Internal => ToolResult::error(json!({
                "error": "Jobs service unavailable",
                "code": Code::Internal.as_str(),
            })),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BoundsMm {
    min_x: f64,
    min_y: f64,
    min_z: f64,
    max_x: f64,
    max_y: f64,
    max_z: f64,
    width_mm: f64,
    depth_mm: f64,
    height_mm: f64,
}

impl From<MeshBounds> for BoundsMm {
    fn from(bounds: MeshBounds) -> Self {
        Self {
            min_x: bounds.min_x,
            min_y: bounds.min_y,
            min_z: bounds.min_z,
            max_x: bounds.max_x,
            max_y: bounds.max_y,
            max_z: bounds.max_z,
            width_mm: bounds.max_x - bounds.min_x,
            depth_mm: bounds.max_y - bounds.min_y,
            height_mm: bounds.max_z - bounds.min_z,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DimensionsUm {
    width_um: u64,
    depth_um: u64,
    height_um: u64,
}

#[derive(Serialize)]
struct StlAnalysis {
    path: String,
    valid: bool,
    triangles: usize,
    vertices: usize,
    bounds_mm: BoundsMm,
    dimensions_um: Option<DimensionsUm>,
    shells_estimate: Option<usize>,
    watertight: bool,
    boundary_edges: usize,
}

#[derive(Serialize)]
struct HardwareConflict {
    field: &'static str,
    left: Value,
    right: Value,
    left_value: Value,
    right_value: Value,
    status: &'static str,
}

impl ProductMcp {
    pub(super) async fn workspace_tool(
        &self,
        name: &str,
        arguments: &Value,
        presented: PresentedCredential,
    ) -> ToolResult {
        match name {
            "analyze_stl_mesh" => self.analyze_stl_mesh(arguments, presented).await,
            "check_hardware_interfaces" => check_hardware_interfaces(arguments),
            "get_job_status" => self.get_job_status(arguments, presented).await,
            "get_workflow_help" => ToolResult::ok(WORKFLOW_GUIDE.to_owned()),
            _ => ToolResult::error(json!({ "error": format!("Unknown tool: {name}") })),
        }
    }

    async fn analyze_stl_mesh(
        &self,
        arguments: &Value,
        presented: PresentedCredential,
    ) -> ToolResult {
        let path = arguments
            .get("path")
            .and_then(Value::as_str)
            .map(js_trim)
            .unwrap_or("");
        if path.is_empty() {
            return MeshToolError::PathRequired.into_result("");
        }
        let Some(source_id) = as_int(arguments.get("source_id")).filter(|id| *id > 0) else {
            return MeshToolError::PathNotFound.into_result(path);
        };
        let sources = self.reads.sources.clone();
        let wait = self.reads.wait;
        let requested_path = path.to_owned();
        let path_for_task = requested_path.clone();
        let outcome = tokio::task::spawn_blocking(move || -> Result<StlAnalysis, MeshToolError> {
            let limits = GeometryLimits::default();
            let bytes = sources
                .read_stl_bytes(
                    presented.into_credential(),
                    source_id,
                    &path_for_task,
                    limits.max_bytes,
                    &AtomicBool::new(false),
                    wait,
                )
                .map_err(map_stl_read_error)?;
            analyze_stl_bytes(path_for_task, &bytes, limits)
        })
        .await;
        match outcome {
            Ok(Ok(analysis)) => match serde_json::to_string(&analysis) {
                Ok(text) => ToolResult::ok(text),
                Err(_) => MeshToolError::Unavailable.into_result(&requested_path),
            },
            Ok(Err(error)) => error.into_result(&requested_path),
            Err(_) => MeshToolError::Unavailable.into_result(&requested_path),
        }
    }

    async fn get_job_status(
        &self,
        arguments: &Value,
        presented: PresentedCredential,
    ) -> ToolResult {
        let job_id = arguments
            .get("job_id")
            .and_then(Value::as_str)
            .map(js_trim)
            .unwrap_or("");
        let jobs = self.reads.jobs.clone();
        let wait = self.reads.wait;
        let credential = job_credential(presented);
        if !job_id.is_empty() {
            let id = job_id.to_owned();
            let outcome = tokio::task::spawn_blocking(move || {
                let snapshot = jobs
                    .read_public(credential, id, &AtomicBool::new(false), wait)
                    .map_err(classify_job_error)?;
                let mut job =
                    serde_json::to_value(&snapshot).map_err(|_| JobStatusError::Internal)?;
                if let Some(fields) = job.as_object_mut() {
                    fields.remove("updated_at");
                }
                serde_json::to_string(&json!({ "job": job })).map_err(|_| JobStatusError::Internal)
            })
            .await;
            return match outcome {
                Ok(Ok(text)) => ToolResult::ok(text),
                Ok(Err(error)) => error.into_result(),
                Err(_) => JobStatusError::Unavailable.into_result(),
            };
        }
        let filter = job_list_filter(arguments);
        let outcome = tokio::task::spawn_blocking(move || {
            let listed = jobs
                .list_retained(credential, filter, &AtomicBool::new(false), wait)
                .map_err(classify_job_error)?;
            serde_json::to_string(&json!({ "jobs": &*listed }))
                .map_err(|_| JobStatusError::Internal)
        })
        .await;
        match outcome {
            Ok(Ok(text)) => ToolResult::ok(text),
            Ok(Err(error)) => error.into_result(),
            Err(_) => JobStatusError::Unavailable.into_result(),
        }
    }
}

fn map_stl_read_error(error: StlReadError) -> MeshToolError {
    match error {
        StlReadError::NotSynchronized => MeshToolError::SourceNotSynchronized,
        StlReadError::FileNotFound => MeshToolError::PathNotFound,
        StlReadError::TooLarge => MeshToolError::InvalidMesh,
        StlReadError::Writer(failure) => MeshToolError::Storage(writer_failure(&failure)),
    }
}

fn canonical_vertex(vertex: [f64; 3]) -> [u64; 3] {
    let normalize = |coord: f64| {
        if coord == 0.0 {
            0.0_f64.to_bits()
        } else {
            coord.to_bits()
        }
    };
    [
        normalize(vertex[0]),
        normalize(vertex[1]),
        normalize(vertex[2]),
    ]
}

#[derive(Clone, Copy)]
enum EdgeIncident {
    One(usize),
    Two(usize, usize),
    Many,
}

impl EdgeIncident {
    fn push(&mut self, face_idx: usize) {
        *self = match *self {
            Self::One(first) => Self::Two(first, face_idx),
            Self::Two(_, _) | Self::Many => Self::Many,
        };
    }

    fn count(self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Two(_, _) => 2,
            Self::Many => 3,
        }
    }
}

fn find_root(parent: &mut [usize], mut node: usize) -> usize {
    while parent[node] != node {
        parent[node] = parent[parent[node]];
        node = parent[node];
    }
    node
}

fn count_connected_shells(
    triangles: usize,
    edges: &HashMap<([u64; 3], [u64; 3]), EdgeIncident>,
) -> usize {
    let mut parent: Vec<usize> = (0..triangles).collect();
    let mut components = triangles;
    for incident in edges.values() {
        if let EdgeIncident::Two(a, b) = *incident {
            let root_a = find_root(&mut parent, a);
            let root_b = find_root(&mut parent, b);
            if root_a != root_b {
                parent[root_b] = root_a;
                components -= 1;
            }
        }
    }
    components
}

fn analyze_stl_bytes(
    path: String,
    bytes: &[u8],
    limits: GeometryLimits,
) -> Result<StlAnalysis, MeshToolError> {
    let (vertices, bounds) = mesh(bytes, limits).map_err(|_| MeshToolError::InvalidMesh)?;
    let triangles = vertices.len() / 3;
    let mut edges: HashMap<([u64; 3], [u64; 3]), EdgeIncident> = HashMap::new();
    for (face_idx, face) in vertices.as_chunks::<3>().0.iter().enumerate() {
        let [a, b, c] = [
            canonical_vertex(face[0]),
            canonical_vertex(face[1]),
            canonical_vertex(face[2]),
        ];
        for (left, right) in [(a, b), (b, c), (c, a)] {
            let key = if left <= right {
                (left, right)
            } else {
                (right, left)
            };
            edges
                .entry(key)
                .and_modify(|incident| incident.push(face_idx))
                .or_insert(EdgeIncident::One(face_idx));
        }
    }
    let boundary_edges = edges.values().filter(|entry| entry.count() == 1).count();
    let watertight = edges.values().all(|entry| entry.count() == 2);
    let shells_estimate = watertight.then(|| count_connected_shells(triangles, &edges));
    let parsed = ParsedMesh { triangles, bounds };
    let dimensions_um = dimensions_um(&parsed).ok().map(|dims| DimensionsUm {
        width_um: dims.width_um.get(),
        depth_um: dims.depth_um.get(),
        height_um: dims.height_um.get(),
    });
    Ok(StlAnalysis {
        path,
        valid: true,
        triangles,
        vertices: vertices.len(),
        bounds_mm: BoundsMm::from(bounds),
        dimensions_um,
        shells_estimate,
        watertight,
        boundary_edges,
    })
}

fn check_hardware_interfaces(arguments: &Value) -> ToolResult {
    match compare_hardware_interfaces(arguments) {
        Ok(body) => ToolResult::ok(body),
        Err(error) => error.into_result(),
    }
}

struct ByteLimitWriter {
    written: usize,
    limit: usize,
}

impl std::io::Write for ByteLimitWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.written = self.written.saturating_add(buf.len());
        if self.written > self.limit {
            return Err(std::io::Error::other("byte limit exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn exceeds_json_limit<T: Serialize + ?Sized>(value: &T, limit: usize) -> bool {
    let mut writer = ByteLimitWriter { written: 0, limit };
    serde_json::to_writer(&mut writer, value).is_err()
}

fn validate_interface(interface: &Map<String, Value>) -> Result<(), HardwareCheckError> {
    if let Some(name) = interface.get("name").filter(|value| !value.is_null()) {
        let too_long = match name.as_str() {
            Some(text) => text.len() > MAX_INTERFACE_NAME_BYTES,
            None => exceeds_json_limit(name, MAX_INTERFACE_NAME_BYTES),
        };
        if too_long {
            return Err(HardwareCheckError::InterfaceNameTooLong);
        }
    }
    for field in INTERFACE_FIELDS {
        if let Some(value) = interface.get(field).filter(|value| !value.is_null())
            && exceeds_json_limit(value, MAX_INTERFACE_VALUE_BYTES)
        {
            return Err(HardwareCheckError::InterfaceValueTooLarge);
        }
    }
    if exceeds_json_limit(interface, MAX_INTERFACE_BYTES) {
        return Err(HardwareCheckError::InterfaceTooLarge);
    }
    Ok(())
}

fn compare_hardware_interfaces(arguments: &Value) -> Result<String, HardwareCheckError> {
    let Some(raw_interfaces) = arguments.get("interfaces").and_then(Value::as_array) else {
        return Err(HardwareCheckError::InterfacesRequired);
    };
    if raw_interfaces.len() > MAX_INTERFACES {
        return Err(HardwareCheckError::TooManyInterfaces);
    }
    let interfaces: Vec<&Map<String, Value>> =
        raw_interfaces.iter().filter_map(Value::as_object).collect();
    for interface in &interfaces {
        validate_interface(interface)?;
    }
    let mut conflicts = Vec::new();
    for (i, left) in interfaces.iter().enumerate() {
        for (j, right) in interfaces.iter().enumerate().skip(i + 1) {
            for field in INTERFACE_FIELDS {
                let Some(left_value) = left.get(field).filter(|value| !value.is_null()) else {
                    continue;
                };
                let Some(right_value) = right.get(field).filter(|value| !value.is_null()) else {
                    continue;
                };
                if !json_values_equal(left_value, right_value) {
                    if conflicts.len() >= MAX_CONFLICTS {
                        return Err(HardwareCheckError::TooManyConflicts);
                    }
                    conflicts.push(HardwareConflict {
                        field,
                        left: interface_label(left, i),
                        right: interface_label(right, j),
                        left_value: left_value.clone(),
                        right_value: right_value.clone(),
                        status: "review_required",
                    });
                }
            }
        }
    }
    let output = json!({
        "interfaces": interfaces,
        "compatible": conflicts.is_empty(),
        "conflicts": conflicts,
    });
    let serialized =
        serde_json::to_string(&output).map_err(|_| HardwareCheckError::OutputTooLarge)?;
    if serialized.len() > MAX_OUTPUT_BYTES {
        return Err(HardwareCheckError::OutputTooLarge);
    }
    Ok(serialized)
}

fn interface_label(interface: &Map<String, Value>, index: usize) -> Value {
    interface
        .get("name")
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| Value::String(format!("interface_{index}")))
}

fn json_values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => {
            if a == b {
                true
            } else if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
                fa == fb
            } else {
                false
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| json_values_equal(x, y))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, va)| b.get(k).is_some_and(|vb| json_values_equal(va, vb)))
        }
        _ => false,
    }
}

fn job_list_filter(arguments: &Value) -> LegacyListFilter {
    let status = match arguments.get("status").and_then(Value::as_str) {
        None | Some("") => LegacyStatusFilter::Any,
        Some(value) if VALID_JOB_STATUSES.contains(&value) => {
            LegacyStatusFilter::Exact(value.to_owned())
        }
        Some(_) => LegacyStatusFilter::NoMatch,
    };
    let profile = match arguments.get("profile_id") {
        None | Some(Value::Null) => LegacyProfileFilter::Any,
        Some(raw) => match as_int(Some(raw)) {
            Some(id) if id > 0 => LegacyProfileFilter::Exact(id as u64),
            Some(_) => LegacyProfileFilter::NoMatch,
            None => LegacyProfileFilter::Any,
        },
    };
    let since_millis = parse_since_millis(arguments.get("since"));
    LegacyListFilter {
        status,
        since_millis,
        profile,
    }
}

fn parse_since_millis(raw: Option<&Value>) -> Option<i64> {
    let text = raw.and_then(Value::as_str)?.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(dt) =
        time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
    {
        return i64::try_from(dt.unix_timestamp_nanos() / 1_000_000).ok();
    }
    let mut parts = text.split('-');
    let (Some(y), Some(m), Some(d), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let year: i32 = y.parse().ok()?;
    let month_num: u8 = m.parse().ok()?;
    let month = time::Month::try_from(month_num).ok()?;
    let day: u8 = d.parse().ok()?;
    let date = time::Date::from_calendar_date(year, month, day).ok()?;
    let dt = date.midnight().assume_utc();
    i64::try_from(dt.unix_timestamp_nanos() / 1_000_000).ok()
}

fn classify_job_error(error: anyhow::Error) -> JobStatusError {
    if let Some(admission) = crate::problem::writer_admission(&error) {
        return match admission {
            Admission::Full | Admission::Stopped => JobStatusError::Unavailable,
        };
    }
    if matches!(
        error.downcast_ref::<JobFailure>(),
        Some(JobFailure::CommitUnknown)
    ) {
        return JobStatusError::Unavailable;
    }
    if let Some(access) = error.downcast_ref::<JobAccessFailure>() {
        return match access {
            JobAccessFailure::NotFound | JobAccessFailure::InternalOnly => JobStatusError::NotFound,
            JobAccessFailure::Capacity | JobAccessFailure::Stopped => JobStatusError::Unavailable,
        };
    }
    if let Some(auth) = error.downcast_ref::<AuthFailure>() {
        return match auth {
            AuthFailure::SessionRequired
            | AuthFailure::InvalidCredentials
            | AuthFailure::CredentialChanged
            | AuthFailure::OwnerMappingRequired => JobStatusError::Unauthorized,
            AuthFailure::QueueFull | AuthFailure::CommitUnknown | AuthFailure::Stopped => {
                JobStatusError::Unavailable
            }
            _ => JobStatusError::Internal,
        };
    }
    JobStatusError::Internal
}
