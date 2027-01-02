use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::str::FromStr;

/// Represents the type/platform of a connected device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceType {
    Android,
    IOS,
    Linux,
    Windows,
    MacOS,
    Unknown,
}

impl DeviceType {
    pub fn as_str(&self) -> &'static str {
        match self {
            DeviceType::Android => "Android",
            DeviceType::IOS => "iOS",
            DeviceType::Linux => "Linux",
            DeviceType::Windows => "Windows",
            DeviceType::MacOS => "macOS",
            DeviceType::Unknown => "Unknown",
        }
    }
}

impl std::str::FromStr for DeviceType {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "android" | "mobile" | "phone" => Ok(DeviceType::Android),
            "ios" | "iphone" | "ipad" => Ok(DeviceType::IOS),
            "linux" => Ok(DeviceType::Linux),
            "windows" => Ok(DeviceType::Windows),
            "macos" => Ok(DeviceType::MacOS),
            "unknown" => Ok(DeviceType::Unknown),
            "" => Err(()),
            // Callers that consume peer-controlled discovery data can choose
            // to fall back to Unknown explicitly. Keeping parsing strict makes
            // invalid labels visible at the API boundary and protects the
            // string contract used by the FFI layer.
            _ => Err(()),
        }
    }
}

/// What kind of Connected node a device is. Kept separate from [`DeviceType`]
/// (the operating system) so a Linux machine can be either a desktop or a
/// headless server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    Server,
    Desktop,
    Mobile,
    #[default]
    Unknown,
}

impl DeviceRole {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceRole::Server => "server",
            DeviceRole::Desktop => "desktop",
            DeviceRole::Mobile => "mobile",
            DeviceRole::Unknown => "unknown",
        }
    }

    /// Backward-compatible role inference for peers that do not advertise a
    /// role yet (everything predating the role TXT record / NodeInfo RPC).
    pub fn from_device_type(device_type: DeviceType) -> Self {
        match device_type {
            DeviceType::Linux | DeviceType::Windows | DeviceType::MacOS => DeviceRole::Desktop,
            DeviceType::Android | DeviceType::IOS => DeviceRole::Mobile,
            DeviceType::Unknown => DeviceRole::Unknown,
        }
    }
}

impl FromStr for DeviceRole {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "server" => Ok(DeviceRole::Server),
            "desktop" | "laptop" | "pc" => Ok(DeviceRole::Desktop),
            "mobile" | "phone" | "tablet" => Ok(DeviceRole::Mobile),
            "unknown" | "" => Ok(DeviceRole::Unknown),
            _ => Err(()),
        }
    }
}

/// A feature a node can offer to or use with a peer. Capabilities advertised
/// over discovery are display hints; servers must enforce authorization on
/// every incoming request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceCapability {
    #[serde(rename = "files.send")]
    FilesSend,
    #[serde(rename = "files.receive")]
    FilesReceive,
    #[serde(rename = "status.read")]
    StatusRead,
    #[serde(rename = "shares.read")]
    SharesRead,
    #[serde(rename = "shares.write")]
    SharesWrite,
    #[serde(rename = "inbox.read")]
    InboxRead,
    #[serde(rename = "clipboard")]
    Clipboard,
    #[serde(rename = "media")]
    Media,
    #[serde(rename = "telephony")]
    Telephony,
    #[serde(rename = "remote_input")]
    RemoteInput,
    #[serde(rename = "remote_commands")]
    RemoteCommands,
}

impl DeviceCapability {
    pub const ALL: &'static [DeviceCapability] = &[
        DeviceCapability::FilesSend,
        DeviceCapability::FilesReceive,
        DeviceCapability::StatusRead,
        DeviceCapability::SharesRead,
        DeviceCapability::SharesWrite,
        DeviceCapability::InboxRead,
        DeviceCapability::Clipboard,
        DeviceCapability::Media,
        DeviceCapability::Telephony,
        DeviceCapability::RemoteInput,
        DeviceCapability::RemoteCommands,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DeviceCapability::FilesSend => "files.send",
            DeviceCapability::FilesReceive => "files.receive",
            DeviceCapability::StatusRead => "status.read",
            DeviceCapability::SharesRead => "shares.read",
            DeviceCapability::SharesWrite => "shares.write",
            DeviceCapability::InboxRead => "inbox.read",
            DeviceCapability::Clipboard => "clipboard",
            DeviceCapability::Media => "media",
            DeviceCapability::Telephony => "telephony",
            DeviceCapability::RemoteInput => "remote_input",
            DeviceCapability::RemoteCommands => "remote_commands",
        }
    }
}

impl FromStr for DeviceCapability {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim().to_ascii_lowercase();
        DeviceCapability::ALL
            .iter()
            .copied()
            .find(|capability| capability.as_str() == value)
            .ok_or(())
    }
}

/// Deduplicated, order-preserving set of capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceCapabilities(Vec<DeviceCapability>);

impl DeviceCapabilities {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_list(capabilities: impl IntoIterator<Item = DeviceCapability>) -> Self {
        let mut set = Self::new();
        for capability in capabilities {
            set.insert(capability);
        }
        set
    }

    pub fn insert(&mut self, capability: DeviceCapability) {
        if !self.0.contains(&capability) {
            self.0.push(capability);
        }
    }

    pub fn remove(&mut self, capability: DeviceCapability) {
        self.0.retain(|item| *item != capability);
    }

    pub fn contains(&self, capability: DeviceCapability) -> bool {
        self.0.contains(&capability)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = DeviceCapability> + '_ {
        self.0.iter().copied()
    }

    pub fn extend(&mut self, other: &DeviceCapabilities) {
        for capability in other.iter() {
            self.insert(capability);
        }
    }

    pub fn union(&self, other: &DeviceCapabilities) -> DeviceCapabilities {
        let mut result = self.clone();
        result.extend(other);
        result
    }

    pub fn from_csv(value: &str) -> Self {
        Self::from_list(
            value
                .split(',')
                .filter_map(|item| DeviceCapability::from_str(item).ok()),
        )
    }

    pub fn to_csv(&self) -> String {
        self.0
            .iter()
            .map(|capability| capability.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Capabilities assumed for a node that does not advertise any (old peers)
    /// or as a baseline before a server adds its configured extras.
    pub fn for_role(role: DeviceRole) -> Self {
        use DeviceCapability::*;
        match role {
            DeviceRole::Server => Self::from_list([FilesSend, FilesReceive, StatusRead]),
            DeviceRole::Desktop => Self::from_list([
                FilesSend,
                FilesReceive,
                Clipboard,
                Media,
                Telephony,
                RemoteInput,
                RemoteCommands,
            ]),
            DeviceRole::Mobile => Self::from_list([
                FilesSend,
                FilesReceive,
                Clipboard,
                Media,
                Telephony,
                RemoteInput,
                RemoteCommands,
            ]),
            DeviceRole::Unknown => Self::from_list([FilesSend, FilesReceive]),
        }
    }
}

/// Represents a network peer that Can connect or has connected to the current node.
///
/// This struct holds all of the necessary network and identity information required
/// to establish, authenticate, and manage an active `QUIC` connection session.
///
/// The `id` is typically expected to be a unique cryptographic fingerprint (like a TLS cert hash)
/// or a universally unique identifier generated by the peer upon first installation.
fn default_protocol_version() -> u32 {
    crate::MIN_COMPATIBLE_PROTOCOL_VERSION
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Device {
    /// A unique identifier for the device (typically a TLS fingerprint or UUID).
    pub id: String,
    /// A human-readable display name for the device, synced from the peer's settings.
    pub name: String,
    /// The IP address of the device (kept as a string for easy Serialization).
    pub ip: String,
    /// The discovery or transport port the device is listening on.
    pub port: u16,
    /// The operating system the device is running.
    pub device_type: DeviceType,
    /// What kind of Connected node this is (desktop, server, mobile).
    #[serde(default)]
    pub role: DeviceRole,
    /// Advertised capabilities. Display hints only; servers enforce access.
    #[serde(default)]
    pub capabilities: DeviceCapabilities,
    /// Protocol version for the current wire protocol.
    #[serde(default = "default_protocol_version")]
    pub protocol_version: u32,
}

impl Device {
    /// Creates a new `Device` instance from the given network and identity parameters.
    pub fn new(id: String, name: String, ip: IpAddr, port: u16, device_type: DeviceType) -> Self {
        let role = DeviceRole::from_device_type(device_type);
        Self {
            id,
            name,
            ip: ip.to_string(),
            port,
            device_type,
            role,
            capabilities: DeviceCapabilities::for_role(role),
            // Keep in lockstep with discovery's PROTOCOL_VERSION — both now
            // derive from the single constant in lib.rs.
            protocol_version: crate::PROTOCOL_VERSION,
        }
    }

    /// Create with explicit protocol version (for discovery).
    pub fn new_with_version(
        id: String,
        name: String,
        ip: IpAddr,
        port: u16,
        device_type: DeviceType,
        protocol_version: u32,
    ) -> Self {
        let role = DeviceRole::from_device_type(device_type);
        Self {
            id,
            name,
            ip: ip.to_string(),
            port,
            device_type,
            role,
            capabilities: DeviceCapabilities::for_role(role),
            protocol_version: protocol_version.max(crate::MIN_COMPATIBLE_PROTOCOL_VERSION),
        }
    }

    pub fn with_identity(mut self, role: DeviceRole, capabilities: DeviceCapabilities) -> Self {
        self.role = role;
        self.capabilities = capabilities;
        self
    }

    pub fn has_capability(&self, capability: DeviceCapability) -> bool {
        self.capabilities.contains(capability)
    }

    pub fn ip_addr(&self) -> Option<IpAddr> {
        match self.ip.parse() {
            Ok(addr) => Some(addr),
            Err(e) => {
                tracing::warn!(
                    "Failed to parse IP address '{}' for device {}: {}",
                    self.ip,
                    self.id,
                    e
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_and_capability_csv_round_trip() {
        assert_eq!("server".parse::<DeviceRole>().unwrap(), DeviceRole::Server);
        assert_eq!(
            "desktop".parse::<DeviceRole>().unwrap(),
            DeviceRole::Desktop
        );
        assert_eq!(
            DeviceRole::from_device_type(DeviceType::Linux),
            DeviceRole::Desktop
        );
        assert_eq!(
            DeviceRole::from_device_type(DeviceType::Android),
            DeviceRole::Mobile
        );

        let caps = DeviceCapabilities::from_csv("files.send, shares.read,status.read,unknown");
        assert!(caps.contains(DeviceCapability::FilesSend));
        assert!(caps.contains(DeviceCapability::SharesRead));
        assert!(caps.contains(DeviceCapability::StatusRead));
        assert_eq!(caps.iter().count(), 3);
        assert_eq!(
            DeviceCapabilities::from_csv(&caps.to_csv()),
            caps,
            "CSV serialization must be stable and lossless"
        );
    }

    #[test]
    fn server_role_defaults_to_files_and_status() {
        let caps = DeviceCapabilities::for_role(DeviceRole::Server);
        assert!(caps.contains(DeviceCapability::FilesSend));
        assert!(caps.contains(DeviceCapability::FilesReceive));
        assert!(caps.contains(DeviceCapability::StatusRead));
        assert!(!caps.contains(DeviceCapability::Clipboard));
        assert!(!caps.contains(DeviceCapability::SharesRead));
    }

    #[test]
    fn device_constructor_derives_role_and_capabilities_but_can_be_overridden() {
        let ip = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let desktop = Device::new(
            "id".into(),
            "Linux Box".into(),
            ip,
            47999,
            DeviceType::Linux,
        );
        assert_eq!(desktop.role, DeviceRole::Desktop);
        assert!(desktop.capabilities.contains(DeviceCapability::Clipboard));

        let server = desktop.with_identity(
            DeviceRole::Server,
            DeviceCapabilities::from_list([
                DeviceCapability::FilesSend,
                DeviceCapability::SharesRead,
            ]),
        );
        assert_eq!(server.role, DeviceRole::Server);
        assert!(server.has_capability(DeviceCapability::SharesRead));
        assert!(!server.has_capability(DeviceCapability::Clipboard));
    }
}
