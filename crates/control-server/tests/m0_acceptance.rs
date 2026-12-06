//! M0 End-to-End Acceptance & Isolation Tests for Astmora Link:
//! - Simplified personal authentication (password -> access key, direct access key, key revocation)
//! - Unified personal asset catalog (phone, desktop, server, NAS, MySQL, Redis, IoT actions)
//! - Strict target-lock micro-isolation for proxied service assets (no gateway pivoting)
//! - Device-to-device interconnection (Default Deny, explicit One-Way, Bidirectional, Mesh group, Deny override)
//! - Offline Ed25519 ticket verification, anti-replay cache, relay ticket verification, and Dual-Lock sovereignty

use astmora_control_proto::{
    AccessKeyKind, ActionSpec, AssetKind, DenyCode, GroupTopology, JoinNodeRequest,
    LinkDestination, LinkDirection, LinkPrincipal, LoginRequest, Platform, RuleEffect,
};
use astmora_control_server::{ControlEngine, ControlStore, ServerError};
use astmora_identity::{
    Capability, CapabilitySet, InboundConfirmation, InboundMode, LocalSovereigntyPolicy,
    NodeKeypair, PolicyDenyReason, PortProtocol, TargetRule, TicketError, TicketVerifier,
};
use serde_json::json;

struct PersonalLab {
    engine: ControlEngine,
    owner_account_id: String,
    owner_key: String,
    owner_key_id: String,
    phone_kp: NodeKeypair,
    phone_asset_id: String,
    nas_kp: NodeKeypair,
    nas_asset_id: String,
    vps_kp: NodeKeypair,
    vps_asset_id: String,
    pi_kp: NodeKeypair,
    pi_asset_id: String,
    mysql_asset_id: String,
    iot_asset_id: String,
    now: i64,
}

impl PersonalLab {
    fn setup() -> Self {
        let now = 1_795_680_000;
        let store = ControlStore::open_in_memory("personal.alice.astmora").unwrap();
        let engine = ControlEngine::new(store);

        let (account, login) = engine
            .bootstrap_owner("alice", "super-strong-pass-123", now)
            .unwrap();

        let (_, join_key) = engine
            .create_access_key(
                AccessKeyKind::Join,
                &account.id,
                "personal-onboarding",
                None,
                None,
                &Capability::all(),
                Some(10),
                Some(now + 3600),
                now,
            )
            .unwrap();

        let phone_kp = NodeKeypair::generate();
        let phone_joined = engine
            .join_node(
                &JoinNodeRequest {
                    join_key: join_key.clone(),
                    ed25519_pub: phone_kp.ed25519_public(),
                    x25519_pub: phone_kp.x25519_public(),
                    name: "OPPO-Phone".into(),
                    platform: Platform::Android,
                    asset_kind: AssetKind::Phone,
                    actions: vec![
                        ActionSpec {
                            name: "ui.screen".into(),
                            description: "Capture screenshot with OCR".into(),
                            params_schema: json!({"type": "object"}),
                            dangerous: false,
                            required_cap: Capability::Observe,
                        },
                        ActionSpec {
                            name: "ui.click".into(),
                            description: "Click UI target".into(),
                            params_schema: json!({"type": "object", "required": ["target"]}),
                            dangerous: true,
                            required_cap: Capability::Control,
                        },
                    ],
                },
                now,
            )
            .unwrap();

        let nas_kp = NodeKeypair::generate();
        let nas_joined = engine
            .join_node(
                &JoinNodeRequest {
                    join_key: join_key.clone(),
                    ed25519_pub: nas_kp.ed25519_public(),
                    x25519_pub: nas_kp.x25519_public(),
                    name: "Home-NAS".into(),
                    platform: Platform::Linux,
                    asset_kind: AssetKind::Nas,
                    actions: vec![],
                },
                now,
            )
            .unwrap();

        let vps_kp = NodeKeypair::generate();
        let vps_joined = engine
            .join_node(
                &JoinNodeRequest {
                    join_key: join_key.clone(),
                    ed25519_pub: vps_kp.ed25519_public(),
                    x25519_pub: vps_kp.x25519_public(),
                    name: "Cloud-VPS".into(),
                    platform: Platform::Linux,
                    asset_kind: AssetKind::Server,
                    actions: vec![],
                },
                now,
            )
            .unwrap();

        let pi_kp = NodeKeypair::generate();
        let pi_joined = engine
            .join_node(
                &JoinNodeRequest {
                    join_key,
                    ed25519_pub: pi_kp.ed25519_public(),
                    x25519_pub: pi_kp.x25519_public(),
                    name: "Home-Pi-Gateway".into(),
                    platform: Platform::Linux,
                    asset_kind: AssetKind::Edge,
                    actions: vec![],
                },
                now,
            )
            .unwrap();

        // Mount an unregistered MySQL service asset reachable via Home-NAS Connector (LAN/VPC RDS).
        let mysql = engine
            .register_external_asset(
                &account.id,
                Some(nas_kp.node_id()),
                AssetKind::Mysql,
                "home-mysql",
                "Orders DB",
                Some("10.0.0.8"),
                Some(3306),
                PortProtocol::Tcp,
                &[],
                &["db".into(), "home".into()],
                now,
            )
            .unwrap();

        // Mount an unregistered IoT asset bridged via Raspberry Pi Connector.
        let iot = engine
            .register_external_asset(
                &account.id,
                Some(pi_kp.node_id()),
                AssetKind::Iot,
                "living-room-light",
                "客厅主灯",
                None,
                None,
                PortProtocol::Tcp,
                &[ActionSpec {
                    name: "mijia.light.set".into(),
                    description: "Turn light on/off and set brightness".into(),
                    params_schema: json!({"type": "object", "required": ["on"]}),
                    dangerous: false,
                    required_cap: Capability::Control,
                }],
                &["iot".into(), "home".into()],
                now,
            )
            .unwrap();

        // Ensure unique CGNAT virtual IPs were assigned.
        let ips = [
            phone_joined.virtual_ip,
            nas_joined.virtual_ip,
            vps_joined.virtual_ip,
            pi_joined.virtual_ip,
        ];
        assert!(ips.iter().all(|ip| ip.starts_with("10.123.45.")));
        assert_eq!(
            ips.iter().collect::<std::collections::HashSet<_>>().len(),
            4
        );

        Self {
            engine,
            owner_account_id: account.id,
            owner_key: login.access_key,
            owner_key_id: login.key_id,
            phone_kp,
            phone_asset_id: phone_joined.primary_asset_id,
            nas_kp,
            nas_asset_id: nas_joined.primary_asset_id,
            vps_kp,
            vps_asset_id: vps_joined.primary_asset_id,
            pi_kp,
            pi_asset_id: pi_joined.primary_asset_id,
            mysql_asset_id: mysql.id,
            iot_asset_id: iot.id,
            now,
        }
    }
}

#[test]
fn password_login_direct_key_auth_and_instant_revocation() {
    let lab = PersonalLab::setup();

    // Method 1: login with username/password -> get personal access key.
    let login_resp = lab
        .engine
        .login_with_password(
            &LoginRequest {
                username: "alice".into(),
                password: "super-strong-pass-123".into(),
                label: "laptop-cli".into(),
            },
            lab.now + 5,
        )
        .unwrap();
    assert!(login_resp.access_key.starts_with("amk_key_"));

    // Wrong password rejected.
    assert!(matches!(
        lab.engine.login_with_password(
            &LoginRequest {
                username: "alice".into(),
                password: "wrong".into(),
                label: "".into(),
            },
            lab.now + 6,
        ),
        Err(ServerError::InvalidCredentials)
    ));

    // Method 2: use access key directly to list all 6 personal assets (4 nodes + MySQL + IoT).
    let assets = lab
        .engine
        .list_visible_assets(&login_resp.access_key, lab.now + 10)
        .unwrap();
    assert_eq!(assets.len(), 6);
    assert!(assets.iter().any(|a| a.id == lab.nas_asset_id));

    // Revoking this key immediately blocks further requests and yields a RevokePush.
    let push = lab
        .engine
        .revoke_access_key(&login_resp.key_id, "rotated laptop cli key", lab.now + 15)
        .unwrap();
    assert!(matches!(
        lab.engine
            .list_visible_assets(&login_resp.access_key, lab.now + 16),
        Err(ServerError::InvalidAccessKey)
    ));

    // Receiving node applies RevokePush and rejects active tickets issued by that key in <1s.
    let grant = lab
        .engine
        .authorize_asset_connect(
            &lab.owner_key,
            lab.phone_kp.node_id(),
            &lab.iot_asset_id,
            &CapabilitySet::from_iter([Capability::Control]),
            &[],
            0x1001,
            lab.now + 20,
        )
        .unwrap();
    let mut verifier = TicketVerifier::new(
        lab.engine.domain_id(),
        lab.engine.server_root_pubkey(),
        lab.pi_kp.node_id(),
    );
    let verified = verifier
        .verify_connect_ticket(
            &grant.signed_ticket,
            &lab.phone_kp.ed25519_public(),
            lab.now + 21,
        )
        .unwrap();
    assert!(!verifier.is_session_revoked(&verified));

    // Push revocation for owner's key -> active session immediately marked revoked.
    let owner_push = lab
        .engine
        .revoke_access_key(&lab.owner_key_id, "compromised key", lab.now + 25)
        .unwrap();
    verifier.apply_revocation(owner_push.target, owner_push.ts);
    assert!(verifier.is_session_revoked(&verified));
    // Old laptop key push had different key_id.
    assert_ne!(
        push.target,
        astmora_identity::RevokeTarget::AccessKey(lab.owner_key_id)
    );
}

#[test]
fn proxied_mysql_asset_strictly_locks_target_and_blocks_gateway_pivoting() {
    let lab = PersonalLab::setup();

    // Connecting to `home-mysql` via Home-NAS succeeds and locks target strictly to tcp://10.0.0.8:3306.
    let grant = lab
        .engine
        .authorize_asset_connect(
            &lab.owner_key,
            lab.phone_kp.node_id(),
            &lab.mysql_asset_id,
            &CapabilitySet::from_iter([Capability::PortForward]),
            &[],
            0x2001,
            lab.now + 10,
        )
        .unwrap();
    assert_eq!(grant.dst_node_id, lab.nas_kp.node_id());
    assert_eq!(
        grant.ticket.allowed_targets,
        vec![TargetRule::endpoint("10.0.0.8", PortProtocol::Tcp, 3306).unwrap()]
    );

    // Offline verification + Dual-Lock on Home-NAS confirms 10.0.0.8:3306 allowed, 10.0.0.9:3306 & :22 blocked!
    let mut verifier = TicketVerifier::new(
        lab.engine.domain_id(),
        lab.engine.server_root_pubkey(),
        lab.nas_kp.node_id(),
    );
    let ticket = verifier
        .verify_connect_ticket(
            &grant.signed_ticket,
            &lab.phone_kp.ed25519_public(),
            lab.now + 12,
        )
        .unwrap();
    let eff = LocalSovereigntyPolicy::unattended_server()
        .evaluate_inbound(
            &ticket.caps,
            &ticket.allowed_targets,
            ticket.allowed_actions.as_deref(),
            ticket.confirm_required,
            false,
            InboundConfirmation::None,
        )
        .unwrap();
    assert!(eff.allows_target("10.0.0.8", PortProtocol::Tcp, 3306));
    assert!(!eff.allows_target("10.0.0.9", PortProtocol::Tcp, 3306));
    assert!(!eff.allows_target("127.0.0.1", PortProtocol::Tcp, 22));

    // Trying to pivot through Home-NAS to another host/port using `home-mysql` asset is denied at control plane.
    let pivot_err = lab
        .engine
        .authorize_asset_connect(
            &lab.owner_key,
            lab.phone_kp.node_id(),
            &lab.mysql_asset_id,
            &CapabilitySet::from_iter([Capability::PortForward]),
            &[TargetRule::endpoint("10.0.0.99", PortProtocol::Tcp, 22).unwrap()],
            0x2002,
            lab.now + 15,
        )
        .unwrap_err();
    assert_eq!(pivot_err.deny_code(), DenyCode::TargetNotAllowed);
}

#[test]
fn device_to_device_interconnection_default_deny_one_way_bidirectional_mesh_and_deny_override() {
    let lab = PersonalLab::setup();
    let tun_caps = CapabilitySet::from_iter([Capability::Tun, Capability::PortForward]);

    // 1. Default Deny: Cloud-VPS CANNOT connect to personal OPPO-Phone or Home-NAS without rules.
    let err = lab
        .engine
        .authorize_node_interconnect(
            lab.vps_kp.node_id(),
            lab.phone_kp.node_id(),
            None,
            &tun_caps,
            &[],
            0x3001,
            lab.now + 10,
        )
        .unwrap_err();
    assert_eq!(err.deny_code(), DenyCode::NoMatchingRule);

    // 2. Explicit One-Way Rule: Cloud-VPS -> Home-NAS:5432 allowed, reverse Home-NAS -> Cloud-VPS denied.
    lab.engine
        .add_link_rule(
            100,
            LinkPrincipal::Node(lab.vps_kp.node_id()),
            LinkDestination::Node(lab.nas_kp.node_id()),
            LinkDirection::OneWay,
            CapabilitySet::from_iter([Capability::PortForward]),
            vec![TargetRule::local_port(PortProtocol::Tcp, 5432).unwrap()],
            RuleEffect::Allow,
        )
        .unwrap();

    let one_way_ok = lab
        .engine
        .authorize_node_interconnect(
            lab.vps_kp.node_id(),
            lab.nas_kp.node_id(),
            None,
            &CapabilitySet::from_iter([Capability::PortForward]),
            &[TargetRule::local_port(PortProtocol::Tcp, 5432).unwrap()],
            0x3002,
            lab.now + 12,
        )
        .unwrap();
    assert_eq!(one_way_ok.ticket.actor_id, None);
    assert_eq!(
        one_way_ok.ticket.allowed_targets,
        vec![TargetRule::local_port(PortProtocol::Tcp, 5432).unwrap()]
    );

    // Non-whitelisted port (:22) over that rule is denied.
    let wrong_port = lab
        .engine
        .authorize_node_interconnect(
            lab.vps_kp.node_id(),
            lab.nas_kp.node_id(),
            None,
            &CapabilitySet::from_iter([Capability::PortForward]),
            &[TargetRule::local_port(PortProtocol::Tcp, 22).unwrap()],
            0x3003,
            lab.now + 13,
        )
        .unwrap_err();
    assert_eq!(wrong_port.deny_code(), DenyCode::TargetNotAllowed);

    // Reverse direction (Home-NAS -> Cloud-VPS) is still denied!
    let rev_err = lab
        .engine
        .authorize_node_interconnect(
            lab.nas_kp.node_id(),
            lab.vps_kp.node_id(),
            None,
            &CapabilitySet::from_iter([Capability::PortForward]),
            &[],
            0x3004,
            lab.now + 14,
        )
        .unwrap_err();
    assert_eq!(rev_err.deny_code(), DenyCode::NoMatchingRule);

    // 3. Bidirectional Rule: Home-NAS <-> Home-Pi-Gateway both directions succeed.
    lab.engine
        .add_link_rule(
            100,
            LinkPrincipal::Node(lab.nas_kp.node_id()),
            LinkDestination::Node(lab.pi_kp.node_id()),
            LinkDirection::Bidirectional,
            CapabilitySet::from_iter([Capability::Tun]),
            vec![],
            RuleEffect::Allow,
        )
        .unwrap();
    assert!(
        lab.engine
            .authorize_node_interconnect(
                lab.nas_kp.node_id(),
                lab.pi_kp.node_id(),
                None,
                &CapabilitySet::from_iter([Capability::Tun]),
                &[],
                0x3005,
                lab.now + 15,
            )
            .is_ok()
    );
    assert!(
        lab.engine
            .authorize_node_interconnect(
                lab.pi_kp.node_id(),
                lab.nas_kp.node_id(),
                None,
                &CapabilitySet::from_iter([Capability::Tun]),
                &[],
                0x3006,
                lab.now + 16,
            )
            .is_ok()
    );

    // 4. Interconnect Group (`GroupTopology::Mesh`): placing Cloud-VPS and Home-Pi in a mesh group enables TUN.
    let mesh_grp = lab
        .engine
        .create_group(
            &lab.owner_account_id,
            "personal-mesh",
            GroupTopology::Mesh,
            &CapabilitySet::from_iter([Capability::Tun]),
            lab.now + 17,
        )
        .unwrap();
    lab.engine
        .attach_asset_to_group(
            &mesh_grp.id,
            &lab.vps_asset_id,
            &CapabilitySet::from_iter([Capability::Tun]),
        )
        .unwrap();
    lab.engine
        .attach_asset_to_group(
            &mesh_grp.id,
            &lab.pi_asset_id,
            &CapabilitySet::from_iter([Capability::Tun]),
        )
        .unwrap();
    assert!(
        lab.engine
            .authorize_node_interconnect(
                lab.vps_kp.node_id(),
                lab.pi_kp.node_id(),
                None,
                &CapabilitySet::from_iter([Capability::Tun]),
                &[],
                0x3007,
                lab.now + 18,
            )
            .is_ok()
    );

    // 5. Explicit Deny always overrides Mesh group!
    lab.engine
        .add_link_rule(
            10,
            LinkPrincipal::Node(lab.vps_kp.node_id()),
            LinkDestination::Node(lab.pi_kp.node_id()),
            LinkDirection::OneWay,
            CapabilitySet::from_iter([Capability::Tun]),
            vec![],
            RuleEffect::Deny,
        )
        .unwrap();
    let denied = lab
        .engine
        .authorize_node_interconnect(
            lab.vps_kp.node_id(),
            lab.pi_kp.node_id(),
            None,
            &CapabilitySet::from_iter([Capability::Tun]),
            &[],
            0x3008,
            lab.now + 19,
        )
        .unwrap_err();
    assert_eq!(denied.deny_code(), DenyCode::ExplicitDeny);
}

#[test]
fn dual_lock_protects_personal_phone_and_restricts_ai_to_virtual_display() {
    let lab = PersonalLab::setup();

    // Owner's CLI/AI requests full Observe+Control+Ssh on OPPO-Phone.
    let grant = lab
        .engine
        .authorize_asset_connect(
            &lab.owner_key,
            lab.nas_kp.node_id(),
            &lab.phone_asset_id,
            &CapabilitySet::from_iter([Capability::Observe, Capability::Control, Capability::Ssh]),
            &[],
            0x4001,
            lab.now + 20,
        )
        .unwrap();

    let mut verifier = TicketVerifier::new(
        lab.engine.domain_id(),
        lab.engine.server_root_pubkey(),
        lab.phone_kp.node_id(),
    );
    let ticket = verifier
        .verify_connect_ticket(
            &grant.signed_ticket,
            &lab.nas_kp.ed25519_public(),
            lab.now + 21,
        )
        .unwrap();

    // Replay of identical ticket is immediately rejected.
    assert_eq!(
        verifier.verify_connect_ticket(
            &grant.signed_ticket,
            &lab.nas_kp.ed25519_public(),
            lab.now + 22,
        ),
        Err(TicketError::Replayed)
    );

    // Case A: Phone defaults to `ControllerOnly` -> even owner ticket cannot break into phone!
    assert_eq!(
        LocalSovereigntyPolicy::default().evaluate_inbound(
            &ticket.caps,
            &ticket.allowed_targets,
            ticket.allowed_actions.as_deref(),
            ticket.confirm_required,
            true,
            InboundConfirmation::None,
        ),
        Err(PolicyDenyReason::ControllerOnly)
    );

    // Case B: Phone enables AI control restricted to virtual display + Observe/Control only.
    let phone_policy = LocalSovereigntyPolicy {
        inbound_mode: InboundMode::Unattended,
        managed_only: true,
        allow_ai_agent: true,
        agent_virtual_only: true,
        allowed_caps: CapabilitySet::from_iter([Capability::Observe, Capability::Control]),
        allowed_targets: Some(vec![]),
        allowed_actions: None,
    };
    let eff = phone_policy
        .evaluate_inbound(
            &ticket.caps,
            &ticket.allowed_targets,
            ticket.allowed_actions.as_deref(),
            ticket.confirm_required,
            true,
            InboundConfirmation::None,
        )
        .unwrap();
    assert!(eff.allows_action("ui.screen", Capability::Observe));
    assert!(eff.allows_action("ui.click", Capability::Control));
    assert!(!eff.caps.contains(Capability::Ssh));
    assert!(eff.virtual_display_only);

    // Verify relay ticket offline check passes and records audit entries.
    let rt = grant
        .signed_relay_ticket
        .verify_offline(
            &lab.engine.server_root_pubkey(),
            lab.engine.domain_id(),
            0x4001,
            lab.now + 25,
        )
        .unwrap();
    assert_eq!(rt.dst_node_id, lab.phone_kp.node_id());
    assert!(!lab.engine.store().list_audit_logs().unwrap().is_empty());
}

#[test]
fn scoped_share_key_limits_visibility_capabilities_and_usage_count() {
    let lab = PersonalLab::setup();

    let (_, share_key) = lab
        .engine
        .create_access_key(
            AccessKeyKind::Share,
            &lab.owner_account_id,
            "guest-light-only",
            None,
            Some(std::slice::from_ref(&lab.iot_asset_id)),
            &CapabilitySet::from_iter([Capability::Observe]),
            Some(1),
            Some(lab.now + 300),
            lab.now,
        )
        .unwrap();

    // Guest only sees the 1 shared IoT asset — never sees phone, NAS, VPS, or MySQL.
    let visible = lab
        .engine
        .list_visible_assets(&share_key, lab.now + 10)
        .unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, lab.iot_asset_id);

    // Guest trying to connect to MySQL is blocked by ScopeRestricted.
    let scope_err = lab
        .engine
        .authorize_asset_connect(
            &share_key,
            lab.vps_kp.node_id(),
            &lab.mysql_asset_id,
            &CapabilitySet::from_iter([Capability::PortForward]),
            &[],
            0x5001,
            lab.now + 11,
        )
        .unwrap_err();
    assert_eq!(scope_err.deny_code(), DenyCode::ScopeRestricted);

    // Guest trying to escalate from Observe to Control is denied.
    let cap_err = lab
        .engine
        .authorize_asset_connect(
            &share_key,
            lab.vps_kp.node_id(),
            &lab.iot_asset_id,
            &CapabilitySet::from_iter([Capability::Control]),
            &[],
            0x5002,
            lab.now + 12,
        )
        .unwrap_err();
    assert_eq!(cap_err.deny_code(), DenyCode::EmptyCapabilities);

    // Valid single-use Observe succeeds once, then second attempt fails (max_uses = 1).
    assert!(
        lab.engine
            .authorize_asset_connect(
                &share_key,
                lab.vps_kp.node_id(),
                &lab.iot_asset_id,
                &CapabilitySet::from_iter([Capability::Observe]),
                &[],
                0x5003,
                lab.now + 13,
            )
            .is_ok()
    );
    assert!(matches!(
        lab.engine.authorize_asset_connect(
            &share_key,
            lab.vps_kp.node_id(),
            &lab.iot_asset_id,
            &CapabilitySet::from_iter([Capability::Observe]),
            &[],
            0x5004,
            lab.now + 14,
        ),
        Err(ServerError::InvalidAccessKey)
    ));
}

#[test]
fn unregistered_redis_asset_without_connector_is_served_directly_by_server() {
    let lab = PersonalLab::setup();

    // Register a Redis asset directly in Server catalog with NO terminal Connector node.
    let redis = lab
        .engine
        .register_external_asset(
            &lab.owner_account_id,
            None,
            AssetKind::Redis,
            "cloud-redis",
            "Cache",
            Some("127.0.0.1"),
            Some(6379),
            PortProtocol::Tcp,
            &[],
            &["cache".into()],
            lab.now + 5,
        )
        .unwrap();

    let visible = lab
        .engine
        .list_visible_assets(&lab.owner_key, lab.now + 10)
        .unwrap();
    let entry = visible.iter().find(|a| a.id == redis.id).unwrap();
    assert!(entry.host_node_id.is_none());
    assert!(!entry.is_primary_node);
    assert!(entry.online);

    // Connecting mints a ticket targeting the Server itself locked strictly to tcp://127.0.0.1:6379.
    let grant = lab
        .engine
        .authorize_asset_connect(
            &lab.owner_key,
            lab.phone_kp.node_id(),
            &redis.id,
            &CapabilitySet::from_iter([Capability::PortForward]),
            &[],
            0x6001,
            lab.now + 12,
        )
        .unwrap();
    assert_eq!(grant.dst_node_id, lab.engine.server_root_pubkey().node_id());
    assert_eq!(
        grant.ticket.allowed_targets,
        vec![TargetRule::endpoint("127.0.0.1", PortProtocol::Tcp, 6379).unwrap()]
    );
}

#[test]
fn controller_placeholder_node_upgrades_cleanly_to_joined_tablet_asset() {
    let lab = PersonalLab::setup();
    let tablet_kp = NodeKeypair::generate();

    // Simulate mobile app logging in and opening a ControllerSession before joining as a node.
    let placeholder = lab
        .engine
        .store()
        .ensure_controller_node(
            tablet_kp.ed25519_public(),
            tablet_kp.x25519_public(),
            &lab.owner_account_id,
            "controller",
            Platform::Linux,
            lab.now + 1,
        )
        .unwrap();
    assert_eq!(placeholder.name, "controller");
    assert_eq!(placeholder.platform, Platform::Linux);
    assert!(
        lab.engine
            .store()
            .get_primary_asset_for_node(&placeholder.id)
            .unwrap()
            .is_none()
    );

    let (_, join_key) = lab
        .engine
        .create_access_key(
            AccessKeyKind::Join,
            &lab.owner_account_id,
            "harmonyos-matepad",
            None,
            None,
            &Capability::all(),
            Some(2),
            Some(lab.now + 3600),
            lab.now + 2,
        )
        .unwrap();

    // Now the tablet joins with the same identity keypair as a HarmonyOS tablet asset.
    let joined = lab
        .engine
        .join_node(
            &JoinNodeRequest {
                join_key,
                ed25519_pub: tablet_kp.ed25519_public(),
                x25519_pub: tablet_kp.x25519_public(),
                name: "HUAWEI MatePad Pro Max".into(),
                platform: Platform::Harmonyos,
                asset_kind: AssetKind::Tablet,
                actions: vec![],
            },
            lab.now + 3,
        )
        .unwrap();

    assert_eq!(joined.node_id, placeholder.id);
    assert_eq!(joined.virtual_ip, placeholder.virtual_ip.unwrap());

    let updated_node = lab.engine.store().get_node(&joined.node_id).unwrap().unwrap();
    assert_eq!(updated_node.name, "HUAWEI MatePad Pro Max");
    assert_eq!(updated_node.platform, Platform::Harmonyos);

    let visible = lab
        .engine
        .list_visible_assets(&lab.owner_key, lab.now + 4)
        .unwrap();
    let tablet_asset = visible
        .iter()
        .find(|a| a.id == joined.primary_asset_id)
        .expect("tablet primary asset must be visible after upgrading controller node");
    assert_eq!(tablet_asset.kind, AssetKind::Tablet);
    assert_eq!(tablet_asset.name, "HUAWEI MatePad Pro Max");
    assert_eq!(tablet_asset.host_platform, Some(Platform::Harmonyos));
    assert_eq!(tablet_asset.host_node_id, Some(joined.node_id));
}
