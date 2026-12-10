//! Wire types for attachment security inspection, threat classification, and
//! anti-propagation policy across preview, save, external open, and forwarding.

use serde::{Deserialize, Serialize};

/// Where an attachment's bytes currently reside relative to the local client.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentLocation {
    /// Only metadata is local; bytes remain on the remote server until requested.
    #[default]
    Remote,
    /// Contained inside a locally stored raw RFC 5322 message; extracted on demand
    /// with zero network traffic.
    LocalMessage,
    /// Decoded part bytes are already stored in the local part cache.
    Cached,
}

impl AttachmentLocation {
    /// True when the bytes can be accessed without contacting the mail server.
    #[must_use]
    pub const fn is_local(self) -> bool {
        matches!(self, Self::LocalMessage | Self::Cached)
    }
}

/// User or system action guarded by attachment security policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentAction {
    /// Inline / in-app sandboxed preview.
    Preview,
    /// Save attachment bytes to user-chosen disk path.
    Save,
    /// Hand off to an external OS application.
    OpenExternal,
    /// Re-attach / forward to another recipient (propagation surface).
    Forward,
}

/// Ordered severity of security findings on an attachment.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentRiskLevel {
    /// No threats detected by active inspectors.
    #[default]
    Clean,
    /// Informational security note (e.g. encrypted archive or remote link stripped).
    Notice,
    /// Suspicious indicators (e.g. trailing bytes after image EOF, extension mismatch).
    Suspicious,
    /// High-risk active payload (macros, executables, embedded scripts, archive bombs).
    HighRisk,
    /// Explicitly blocked by a security inspector (confirmed malware / policy deny).
    Blocked,
}

/// Category of an attachment security finding.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AttachmentThreatKind {
    /// Executable binary, script, installer, or OS shortcut.
    ExecutableOrScript,
    /// Filename spoofing (RTLO/bidi overrides, invisible controls, deceptive double extension).
    SpoofedFilename,
    /// Magic bytes contradict the declared MIME type or filename extension.
    TypeMismatch,
    /// Embedded macro or active code (VBA/XLM, OLE2 macros, PDF JS/Launch, RTF objdata).
    ActiveMacro,
    /// Potential steganography or polyglot payload (trailing bytes after EOF, abnormal chunks).
    SteganographySuspicion,
    /// Archive-specific attack (path traversal, zip bomb ratio, nested executables, encrypted).
    ArchiveHazard,
    /// External template, external link/submit action, or remote SVG/document reference.
    ExternalReference,
    /// Malware signature or behavioral hit reported by an AV / YARA / EDR inspector.
    MalwareDetected,
    /// Custom threat category emitted by a third-party security inspector plugin.
    Custom(String),
}

/// Single diagnostic emitted by the built-in scanner or a pluggable inspector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentFinding {
    pub kind: AttachmentThreatKind,
    pub level: AttachmentRiskLevel,
    /// Stable identifier of the inspector that produced this finding.
    pub detector: String,
    /// Short human-readable summary.
    pub summary: String,
    /// Optional technical detail (e.g. matched path inside archive, magic signature).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Aggregated security verdict for an attachment, combining built-in static
/// analysis with any registered external security inspectors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentSecurityReport {
    pub level: AttachmentRiskLevel,
    /// Lowercase hex SHA-256 of the inspected bytes when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// MIME type sniffed from magic bytes when recognized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_mime: Option<String>,
    #[serde(default)]
    pub findings: Vec<AttachmentFinding>,
    /// Policy decision: refuse even in-app preview.
    #[serde(default)]
    pub block_preview: bool,
    /// Policy decision: refuse handing off to external OS apps.
    #[serde(default)]
    pub block_external_open: bool,
    /// Policy decision: block or warn against forwarding to prevent propagation.
    #[serde(default)]
    pub block_forward: bool,
    /// Whether content disarm / stripping is recommended before forwarding or opening.
    #[serde(default)]
    pub strip_recommended: bool,
}

impl AttachmentSecurityReport {
    /// Merges one finding and updates aggregate risk level and policy flags.
    pub fn push(&mut self, finding: AttachmentFinding) {
        if finding.level > self.level {
            self.level = finding.level;
        }
        match finding.kind {
            AttachmentThreatKind::MalwareDetected => {
                self.block_preview = true;
                self.block_external_open = true;
                self.block_forward = true;
                self.strip_recommended = true;
            }
            AttachmentThreatKind::ActiveMacro
            | AttachmentThreatKind::ExecutableOrScript
            | AttachmentThreatKind::SpoofedFilename => {
                self.strip_recommended = true;
                if finding.level >= AttachmentRiskLevel::Blocked {
                    self.block_external_open = true;
                    self.block_forward = true;
                }
            }
            AttachmentThreatKind::SteganographySuspicion
            | AttachmentThreatKind::TypeMismatch
            | AttachmentThreatKind::ArchiveHazard => {
                if finding.level >= AttachmentRiskLevel::HighRisk {
                    self.strip_recommended = true;
                }
                if finding.level >= AttachmentRiskLevel::Blocked {
                    self.block_external_open = true;
                    self.block_forward = true;
                }
            }
            AttachmentThreatKind::ExternalReference | AttachmentThreatKind::Custom(_) => {
                if finding.level >= AttachmentRiskLevel::Blocked {
                    self.block_external_open = true;
                    self.block_forward = true;
                }
            }
        }
        self.findings.push(finding);
    }

    /// Merges another report (e.g. from an external AV/YARA/stego plugin).
    pub fn merge(&mut self, other: Self) {
        if self.sha256.is_none() {
            self.sha256 = other.sha256;
        }
        if self.detected_mime.is_none() {
            self.detected_mime = other.detected_mime;
        }
        for finding in other.findings {
            self.push(finding);
        }
        if other.level > self.level {
            self.level = other.level;
        }
        self.block_preview |= other.block_preview;
        self.block_external_open |= other.block_external_open;
        self.block_forward |= other.block_forward;
        self.strip_recommended |= other.strip_recommended;
    }

    /// True when any finding is at least [`AttachmentRiskLevel::Suspicious`].
    #[must_use]
    pub fn has_warnings(&self) -> bool {
        self.level >= AttachmentRiskLevel::Suspicious
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_escalates_level_and_propagation_flags() {
        let mut report = AttachmentSecurityReport::default();
        assert_eq!(report.level, AttachmentRiskLevel::Clean);
        assert!(!report.has_warnings());

        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::ActiveMacro,
            level: AttachmentRiskLevel::HighRisk,
            detector: "builtin.macro".to_owned(),
            summary: "Contains VBA macro".to_owned(),
            detail: Some("word/vbaProject.bin".to_owned()),
        });
        assert_eq!(report.level, AttachmentRiskLevel::HighRisk);
        assert!(report.strip_recommended);
        assert!(report.has_warnings());

        report.push(AttachmentFinding {
            kind: AttachmentThreatKind::MalwareDetected,
            level: AttachmentRiskLevel::Blocked,
            detector: "plugin.clamav".to_owned(),
            summary: "Matched EICAR signature".to_owned(),
            detail: None,
        });
        assert_eq!(report.level, AttachmentRiskLevel::Blocked);
        assert!(report.block_preview);
        assert!(report.block_external_open);
        assert!(report.block_forward);
    }
}
