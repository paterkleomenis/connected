//! Versioned local IPC protocol shared by the daemon and CLI.

use connected_core::{NodeInfo, ServerStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

pub const IPC_PROTOCOL_VERSION: u32 = 1;
/// Mirrors core's pending pairing request lifetime.
pub const PAIRING_REQUEST_TTL_SECS: u64 = 300;
pub const MAX_IPC_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Request {
    Hello {
        protocol_version: u32,
    },
    Status,
    ListDevices,
    StartPairing {
        target: PairingTarget,
    },
    GetPairingOperation {
        operation_id: String,
    },
    ListPairingRequests,
    ApprovePairing {
        fingerprint: String,
    },
    RejectPairing {
        fingerprint: String,
    },
    Unpair {
        selector: String,
    },
    ListGrants,
    SetGrants {
        selector: String,
        capabilities: Vec<String>,
    },
    RemoteNodeInfo {
        selector: String,
    },
    RemoteStatus {
        selector: String,
    },
    StartSend {
        selector: String,
        address: Option<SocketAddr>,
        paths: Vec<PathBuf>,
    },
    ListTransfers {
        active_only: bool,
        limit: Option<usize>,
        /// Optional ID filter used by follow-mode clients so polling a few
        /// transfers does not copy and serialize the whole history.
        #[serde(default)]
        ids: Option<Vec<String>>,
    },
    CancelTransfer {
        transfer_id: String,
    },
    SubscribeEvents,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairingTarget {
    Device { selector: String },
    Address { ip: IpAddr, port: u16 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Response {
    Hello {
        protocol_version: u32,
        daemon_version: String,
    },
    Status(StatusInfo),
    Devices(Vec<DeviceInfo>),
    PairingStarted(PairingStart),
    PairingOperation(Option<PairingOperation>),
    PairingRequests(Vec<PairingRequestInfo>),
    PairingApproved(PairingApproved),
    PairingRejected {
        fingerprint: String,
    },
    Unpaired {
        fingerprint: String,
        device_id: Option<String>,
        name: String,
    },
    Grants(Vec<GrantInfo>),
    GrantsUpdated(GrantInfo),
    RemoteNodeInfo(NodeInfo),
    RemoteStatus(ServerStatus),
    SendStarted {
        transfers: Vec<TransferInfo>,
    },
    Transfers(Vec<TransferInfo>),
    Cancelled {
        transfer_id: String,
    },
    Subscribed,
    Event(EventEnvelope),
    Ok,
    Error {
        code: ErrorCode,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    NotFound,
    Ambiguous,
    NotTrusted,
    Offline,
    AlreadyTrusted,
    PairingExpired,
    TransferNotActive,
    Internal,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusInfo {
    pub version: String,
    pub protocol_version: u32,
    pub local_name: String,
    pub role: String,
    pub capabilities: Vec<String>,
    pub device_id: String,
    pub fingerprint: String,
    pub port: u16,
    pub address: Option<String>,
    pub inbox: String,
    pub uptime_secs: u64,
    pub started_at: u64,
    pub online_devices: usize,
    pub trusted_devices: usize,
    pub active_transfers: usize,
    pub pending_pairing_requests: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub device_type: String,
    pub role: String,
    pub capabilities: Vec<String>,
    pub online: bool,
    pub trusted: bool,
    pub ip: Option<String>,
    pub port: Option<u16>,
    pub address: Option<String>,
    pub fingerprint: Option<String>,
    pub last_seen: Option<u64>,
}

/// Effective optional server grants for a trusted device. File send/receive is
/// implicit in being trusted; these are the server-specific extras.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantInfo {
    pub device_id: String,
    pub name: String,
    pub fingerprint: String,
    pub grants: Vec<String>,
    pub file_transfer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingRequestInfo {
    pub fingerprint: String,
    pub device_id: String,
    pub device_name: String,
    pub received_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingStart {
    pub operation_id: String,
    pub local_name: String,
    pub local_fingerprint: String,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingOperation {
    pub id: String,
    pub target: String,
    pub target_device_id: Option<String>,
    pub state: PairingState,
    pub error: Option<String>,
    pub started_at: u64,
    pub completed_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    Pending,
    Approved,
    Rejected,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingApproved {
    pub fingerprint: String,
    pub device_id: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    Incoming,
    Outgoing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    Active,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl TransferStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, TransferStatus::Active)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferInfo {
    pub id: String,
    pub direction: TransferDirection,
    pub peer: String,
    pub peer_device_id: Option<String>,
    pub filename: String,
    pub source_path: Option<String>,
    pub destination_path: Option<String>,
    pub bytes_total: u64,
    pub bytes_transferred: u64,
    pub status: TransferStatus,
    pub error: Option<String>,
    pub started_at: u64,
    pub completed_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub seq: u64,
    pub event: String,
    pub data: Value,
}

pub fn error(code: ErrorCode, message: impl Into<String>) -> Response {
    Response::Error {
        code,
        message: message.into(),
    }
}
