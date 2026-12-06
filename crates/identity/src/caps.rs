//! Capabilities, target/port rules, and local sovereignty dual-lock policy evaluation.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use thiserror::Error;

/// Fine-grained capabilities granted on a connection ticket or permitted by local node policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Read-only inspection: node/asset status, UI snapshot, screenshot/OCR, app list.
    Observe,
    /// Interactive / automated action execution: UI actions, virtual display, IoT invoke, clipboard.
    Control,
    /// Remote shell / command execution (`sys.exec`).
    Exec,
    /// SSH port forwarding / terminal session.
    Ssh,
    /// Windows RDP port forwarding session.
    Rdp,
    /// Arbitrary / service TCP or UDP port forwarding (MySQL, Redis, Postgres, Web, etc.).
    PortForward,
    /// System-level L3 TUN virtual IP routing.
    Tun,
    /// Routing traffic through this node as an internet exit node.
    ExitNode,
}

impl Capability {
    pub fn all() -> CapabilitySet {
        CapabilitySet::from_iter([
            Self::Observe,
            Self::Control,
            Self::Exec,
            Self::Ssh,
            Self::Rdp,
            Self::PortForward,
            Self::Tun,
            Self::ExitNode,
        ])
    }
}

/// Deterministic ordered set of capabilities.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CapabilitySet(BTreeSet<Capability>);

impl CapabilitySet {
    pub fn new() -> Self {
        Self(BTreeSet::new())
    }

    pub fn insert(&mut self, cap: Capability) {
        self.0.insert(cap);
    }

    pub fn remove(&mut self, cap: Capability) {
        self.0.remove(&cap);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn contains(&self, cap: Capability) -> bool {
        self.0.contains(&cap)
    }

    /// Checks whether `cap` is satisfied, accounting for implication (`Control` implies `Observe`).
    pub fn satisfies(&self, cap: Capability) -> bool {
        if self.0.contains(&cap) {
            return true;
        }
        matches!(cap, Capability::Observe) && self.0.contains(&Capability::Control)
    }

    /// Pure symmetric set intersection.
    pub fn intersect(&self, other: &Self) -> Self {
        Self(self.0.intersection(&other.0).copied().collect())
    }

    /// Restricts `self` (e.g. requested or ticket capabilities) to those satisfied by `limit`
    /// without injecting unrequested lower capabilities when a stronger request is denied.
    pub fn restrict_to(&self, limit: &Self) -> Self {
        Self(
            self.0
                .iter()
                .copied()
                .filter(|cap| limit.satisfies(*cap))
                .collect(),
        )
    }

    pub fn union(&self, other: &Self) -> Self {
        let mut out = self.0.clone();
        out.extend(other.0.iter().copied());
        Self(out)
    }

    pub fn iter(&self) -> impl Iterator<Item = Capability> + '_ {
        self.0.iter().copied()
    }
}

impl FromIterator<Capability> for CapabilitySet {
    fn from_iter<T: IntoIterator<Item = Capability>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortProtocol {
    Tcp,
    Udp,
    Any,
}

impl PortProtocol {
    pub fn matches(self, actual: PortProtocol) -> bool {
        self == PortProtocol::Any || actual == PortProtocol::Any || self == actual
    }

    pub fn intersect(self, other: PortProtocol) -> Option<PortProtocol> {
        match (self, other) {
            (PortProtocol::Any, p) | (p, PortProtocol::Any) => Some(p),
            (a, b) if a == b => Some(a),
            _ => None,
        }
    }
}

#[derive(Debug, Error)]
pub enum TargetRuleError {
    #[error("invalid target rule '{0}'")]
    Invalid(String),
}

/// Authorized destination endpoint rule enforced by the receiving node for Ch2 port-forwarding
/// and Ch3 TUN ingress firewall.
///
/// `host == None` restricts forwarding to node-local loopback (`127.0.0.1` / `::1`).
/// `host == Some(h)` permits reaching a specific proxied host (e.g. a LAN/VPC MySQL RDS host).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TargetRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub proto: PortProtocol,
    pub start: u16,
    pub end: u16,
}

impl TargetRule {
    pub fn new(
        host: Option<String>,
        proto: PortProtocol,
        start: u16,
        end: u16,
    ) -> Result<Self, TargetRuleError> {
        if start == 0 || start > end {
            return Err(TargetRuleError::Invalid(format!("{start}-{end}")));
        }
        let normalized_host = host
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty());
        Ok(Self {
            host: normalized_host,
            proto,
            start,
            end,
        })
    }

    pub fn local_port(proto: PortProtocol, port: u16) -> Result<Self, TargetRuleError> {
        Self::new(None, proto, port, port)
    }

    pub fn endpoint(
        host: impl Into<String>,
        proto: PortProtocol,
        port: u16,
    ) -> Result<Self, TargetRuleError> {
        Self::new(Some(host.into()), proto, port, port)
    }

    /// Parses compact port specs such as `"5432,6379"`, `"tcp:3306,udp:53,tcp:8000-8080"`, or `"*"`.
    pub fn parse_ports(
        spec: &str,
        default_proto: PortProtocol,
        host: Option<String>,
    ) -> Result<Vec<Self>, TargetRuleError> {
        let mut rules = Vec::new();
        for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (proto, range_str) = if let Some((p, rest)) = part.split_once(':') {
                let proto = match p.to_ascii_lowercase().as_str() {
                    "tcp" => PortProtocol::Tcp,
                    "udp" => PortProtocol::Udp,
                    "any" | "*" => PortProtocol::Any,
                    _ => return Err(TargetRuleError::Invalid(part.to_string())),
                };
                (proto, rest)
            } else {
                (default_proto, part)
            };

            let (start, end) = if range_str == "*" {
                (1u16, 65535u16)
            } else if let Some((a, b)) = range_str.split_once('-') {
                let start: u16 = a
                    .trim()
                    .parse()
                    .map_err(|_| TargetRuleError::Invalid(part.to_string()))?;
                let end: u16 = b
                    .trim()
                    .parse()
                    .map_err(|_| TargetRuleError::Invalid(part.to_string()))?;
                (start, end)
            } else {
                let port: u16 = range_str
                    .trim()
                    .parse()
                    .map_err(|_| TargetRuleError::Invalid(part.to_string()))?;
                (port, port)
            };

            rules.push(Self::new(host.clone(), proto, start, end)?);
        }
        Ok(rules)
    }

    pub fn matches(&self, target_host: &str, proto: PortProtocol, port: u16) -> bool {
        if port < self.start || port > self.end {
            return false;
        }
        if !self.proto.matches(proto) {
            return false;
        }
        let target_norm = target_host.trim().to_ascii_lowercase();
        match self.host.as_deref() {
            None => is_loopback_host(&target_norm),
            Some("*") => true,
            Some(allowed) => allowed == target_norm,
        }
    }

    pub fn intersect_one(&self, other: &Self) -> Option<Self> {
        let proto = self.proto.intersect(other.proto)?;
        let start = self.start.max(other.start);
        let end = self.end.min(other.end);
        if start > end {
            return None;
        }
        let host = match (self.host.as_deref(), other.host.as_deref()) {
            (None, None) => None,
            (Some("*"), h) | (h, Some("*")) => h.map(str::to_string),
            (Some(a), Some(b)) if a == b => Some(a.to_string()),
            (None, Some(h)) | (Some(h), None) if is_loopback_host(h) => None,
            _ => return None,
        };
        Some(Self {
            host,
            proto,
            start,
            end,
        })
    }
}

impl fmt::Display for TargetRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let host = self.host.as_deref().unwrap_or("127.0.0.1");
        let proto = match self.proto {
            PortProtocol::Tcp => "tcp",
            PortProtocol::Udp => "udp",
            PortProtocol::Any => "any",
        };
        if self.start == self.end {
            write!(f, "{proto}://{host}:{}", self.start)
        } else {
            write!(f, "{proto}://{host}:{}-{}", self.start, self.end)
        }
    }
}

pub fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// Computes the pairwise intersection of two target rule lists.
pub fn intersect_targets(lhs: &[TargetRule], rhs: &[TargetRule]) -> Vec<TargetRule> {
    let mut out = Vec::new();
    for a in lhs {
        for b in rhs {
            if let Some(inter) = a.intersect_one(b)
                && !out.contains(&inter)
            {
                out.push(inter);
            }
        }
    }
    out.sort();
    out
}

/// Local inbound sovereignty mode configured on the target node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InboundMode {
    /// Safest default (recommended for personal phones/laptops): rejects all inbound sessions.
    #[default]
    ControllerOnly,
    /// Requires explicit local user approval (or a valid one-time confirmation) before allowing inbound access.
    Confirm,
    /// Automatically admits authorized sessions within the node's local capability whitelist.
    Unattended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundConfirmation {
    None,
    UserApproved,
    ValidOneTimeCode,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PolicyDenyReason {
    #[error("node is configured as controller-only and rejects all inbound sessions")]
    ControllerOnly,
    #[error("inbound connection requires local user confirmation or one-time code")]
    ConfirmationRequired,
    #[error("local policy disables AI/automated agent control on this node")]
    AiAgentDisabled,
    #[error("effective permission intersection between ticket and local policy is empty")]
    EmptyEffectivePermissions,
}

/// Local node sovereignty policy — the second lock in `effective = ticket ∩ local_policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSovereigntyPolicy {
    pub inbound_mode: InboundMode,
    /// When true, rejects un-ticketed LAN-direct connections without a valid server-signed ticket.
    pub managed_only: bool,
    /// Whether AI/CLI automated `Observe`/`Control` actions are allowed on this node.
    pub allow_ai_agent: bool,
    /// On mobile nodes, restricts AI/CLI UI control to isolated virtual displays (never touching main screen).
    pub agent_virtual_only: bool,
    pub allowed_caps: CapabilitySet,
    /// Optional local target/port whitelist (`None` means defer to ticket targets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_targets: Option<Vec<TargetRule>>,
    /// Optional local action-name whitelist (`None` means allow all actions matching `allowed_caps`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_actions: Option<BTreeSet<String>>,
}

impl Default for LocalSovereigntyPolicy {
    fn default() -> Self {
        Self {
            inbound_mode: InboundMode::ControllerOnly,
            managed_only: false,
            allow_ai_agent: false,
            agent_virtual_only: true,
            allowed_caps: CapabilitySet::new(),
            allowed_targets: None,
            allowed_actions: None,
        }
    }
}

impl LocalSovereigntyPolicy {
    /// Preset for unattended servers, NAS, Raspberry Pi, and edge gateways.
    pub fn unattended_server() -> Self {
        Self {
            inbound_mode: InboundMode::Unattended,
            managed_only: true,
            allow_ai_agent: true,
            agent_virtual_only: false,
            allowed_caps: CapabilitySet::from_iter([
                Capability::Observe,
                Capability::Control,
                Capability::Exec,
                Capability::Ssh,
                Capability::PortForward,
                Capability::Tun,
                Capability::ExitNode,
            ]),
            allowed_targets: None,
            allowed_actions: None,
        }
    }

    /// Evaluates the dual-lock intersection (`ticket ∩ local_policy`).
    pub fn evaluate_inbound(
        &self,
        ticket_caps: &CapabilitySet,
        ticket_targets: &[TargetRule],
        ticket_actions: Option<&[String]>,
        ticket_confirm_required: bool,
        is_ai_automation: bool,
        confirmation: InboundConfirmation,
    ) -> Result<EffectivePermissions, PolicyDenyReason> {
        match self.inbound_mode {
            InboundMode::ControllerOnly => return Err(PolicyDenyReason::ControllerOnly),
            InboundMode::Confirm => {
                if confirmation == InboundConfirmation::None {
                    return Err(PolicyDenyReason::ConfirmationRequired);
                }
            }
            InboundMode::Unattended => {
                if ticket_confirm_required && confirmation == InboundConfirmation::None {
                    return Err(PolicyDenyReason::ConfirmationRequired);
                }
            }
        }

        if is_ai_automation && !self.allow_ai_agent {
            return Err(PolicyDenyReason::AiAgentDisabled);
        }

        let effective_caps = ticket_caps.restrict_to(&self.allowed_caps);
        let effective_targets = match &self.allowed_targets {
            Some(local_targets) => intersect_targets(ticket_targets, local_targets),
            None => ticket_targets.to_vec(),
        };

        let effective_actions = match (ticket_actions, &self.allowed_actions) {
            (Some(ta), Some(la)) => {
                let set: BTreeSet<String> =
                    ta.iter().filter(|a| la.contains(*a)).cloned().collect();
                Some(set)
            }
            (Some(ta), None) => Some(ta.iter().cloned().collect()),
            (None, Some(la)) => Some(la.clone()),
            (None, None) => None,
        };

        if effective_caps.is_empty() && effective_targets.is_empty() {
            return Err(PolicyDenyReason::EmptyEffectivePermissions);
        }

        Ok(EffectivePermissions {
            caps: effective_caps,
            allowed_targets: effective_targets,
            allowed_actions: effective_actions,
            virtual_display_only: is_ai_automation && self.agent_virtual_only,
        })
    }
}

/// Final permissions enforced locally by the receiving node after dual-lock evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectivePermissions {
    pub caps: CapabilitySet,
    pub allowed_targets: Vec<TargetRule>,
    pub allowed_actions: Option<BTreeSet<String>>,
    pub virtual_display_only: bool,
}

impl EffectivePermissions {
    pub fn allows_target(&self, host: &str, proto: PortProtocol, port: u16) -> bool {
        self.allowed_targets
            .iter()
            .any(|rule| rule.matches(host, proto, port))
    }

    pub fn allows_action(&self, action: &str, required_cap: Capability) -> bool {
        if !self.caps.satisfies(required_cap) {
            return false;
        }
        match &self.allowed_actions {
            Some(whitelist) => whitelist.contains(action),
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_rule_matching_and_intersection() {
        let rds = TargetRule::endpoint("10.0.0.8", PortProtocol::Tcp, 3306).unwrap();
        assert!(rds.matches("10.0.0.8", PortProtocol::Tcp, 3306));
        assert!(!rds.matches("10.0.0.9", PortProtocol::Tcp, 3306));
        assert!(!rds.matches("10.0.0.8", PortProtocol::Udp, 3306));
        assert!(!rds.matches("10.0.0.8", PortProtocol::Tcp, 22));

        let local_db = TargetRule::local_port(PortProtocol::Tcp, 5432).unwrap();
        assert!(local_db.matches("127.0.0.1", PortProtocol::Tcp, 5432));
        assert!(local_db.matches("localhost", PortProtocol::Tcp, 5432));
        assert!(!local_db.matches("10.0.0.8", PortProtocol::Tcp, 5432));

        let broad = TargetRule::parse_ports("tcp:3000-4000", PortProtocol::Tcp, Some("*".into()))
            .unwrap();
        let inter = intersect_targets(std::slice::from_ref(&rds), &broad);
        assert_eq!(inter, vec![rds]);
    }

    #[test]
    fn dual_lock_enforces_local_sovereignty() {
        let ticket_caps = CapabilitySet::from_iter([
            Capability::Control,
            Capability::Ssh,
            Capability::PortForward,
        ]);
        let targets = vec![TargetRule::local_port(PortProtocol::Tcp, 3306).unwrap()];

        // Default controller-only rejects everything.
        let default_pol = LocalSovereigntyPolicy::default();
        assert_eq!(
            default_pol.evaluate_inbound(
                &ticket_caps,
                &targets,
                None,
                false,
                false,
                InboundConfirmation::None
            ),
            Err(PolicyDenyReason::ControllerOnly)
        );

        // Mobile policy allowing only Observe/Control on virtual display.
        let phone_pol = LocalSovereigntyPolicy {
            inbound_mode: InboundMode::Unattended,
            managed_only: true,
            allow_ai_agent: true,
            agent_virtual_only: true,
            allowed_caps: CapabilitySet::from_iter([Capability::Observe, Capability::Control]),
            allowed_targets: Some(vec![]),
            allowed_actions: None,
        };
        let eff = phone_pol
            .evaluate_inbound(
                &ticket_caps,
                &targets,
                None,
                false,
                true,
                InboundConfirmation::None,
            )
            .unwrap();
        assert!(eff.caps.contains(Capability::Control));
        assert!(!eff.caps.contains(Capability::Ssh));
        assert!(eff.allowed_targets.is_empty());
        assert!(eff.virtual_display_only);
    }
}
