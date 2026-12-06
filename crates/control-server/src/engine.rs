//! Personal control-plane engine: authentication (password -> access key or direct key),
//! node onboarding, unified asset registration, human/AI single-way authorization,
//! device-to-device interconnection evaluation, ticket signing, and <1s revocation.

use crate::error::ServerError;
use crate::store::{
    AccessKeyRecord, AccountRecord, AssetRecord, ControlStore, GroupRecord, NodeRecord,
    verify_password,
};
use astmora_control_proto::{
    AccessKeyKind, ActionSpec, AssetKind, AssetSummary, DenyCode, GroupTopology, JoinNodeRequest,
    JoinNodeResponse, LinkDestination, LinkDirection, LinkPrincipal, LinkRule, LoginRequest,
    LoginResponse, RevokePush, RuleEffect,
};
use astmora_identity::{
    Capability, CapabilitySet, CapabilityTicket, DEFAULT_RELAY_TICKET_TTL_SECS,
    DEFAULT_TICKET_TTL_SECS, Ed25519PublicKey, NodeId, PortProtocol, RelayTicket, RevokeTarget,
    SignedRelayTicket, SignedTicket, TargetRule, X25519PublicKey, intersect_targets,
};
use std::collections::HashSet;
use uuid::Uuid;

/// Web-console authorization for one action on a host node.
#[derive(Debug, Clone)]
pub struct ConsoleInvokeAuth {
    pub node_id: NodeId,
    pub account_id: String,
    pub key_id: String,
    pub granted_caps: CapabilitySet,
}

/// Web-console authorization grant for zero-codec WebSocket media streaming (`WS <-> PeerLink Ch2`).
#[derive(Debug, Clone)]
pub struct ConsoleStreamGrant {
    pub account_id: String,
    pub key_id: String,
    pub bridge_port: u16,
    pub grant: IssuedGrant,
}

/// Web-console authorization result for generating a standard Windows `.rdp` launch file.
#[derive(Debug, Clone)]
pub struct ConsoleRdpInfo {
    pub account_id: String,
    pub key_id: String,
    pub asset_id: String,
    pub asset_name: String,
    pub host_node_id: Option<NodeId>,
    pub default_host: String,
    pub default_port: u16,
}

fn required_cap_for(asset: &AssetRecord, action: &str) -> Capability {
    if let Some(spec) = asset.actions.iter().find(|spec| spec.name == action) {
        return spec.required_cap;
    }
    match action {
        "node.status"
        | "screen.capture"
        | "clipboard.get"
        | "ui.snapshot"
        | "ui.screen"
        | "ui.capture"
        | "device.status"
        | "desktop.status"
        | "virtual.list"
        | "android.apps"
        | "android.virtual.list"
        | "android.shell.status"
        | "fs.list"
        | "fs.read"
        | "fs.read_bytes"
        | "fs.glob"
        | "fs.grep" => Capability::Observe,
        "sys.exec"
        | "sys.shell"
        | "fs.write"
        | "fs.edit"
        | "fs.mkdir"
        | "fs.delete" => Capability::Exec,
        _ => Capability::Control,
    }
}

/// Issued authorization grant returned by `ControlEngine` to populate `ConnectGrant` & `IncomingHint`.
#[derive(Debug, Clone)]
pub struct IssuedGrant {
    pub session_id: u64,
    pub dst_node_id: NodeId,
    pub dst_ed25519_pub: Ed25519PublicKey,
    pub dst_x25519_pub: X25519PublicKey,
    pub ticket: CapabilityTicket,
    pub signed_ticket: SignedTicket,
    pub signed_relay_ticket: SignedRelayTicket,
}

pub struct ControlEngine {
    store: ControlStore,
}

impl ControlEngine {
    pub fn new(store: ControlStore) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &ControlStore {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut ControlStore {
        &mut self.store
    }

    pub fn domain_id(&self) -> &str {
        self.store.domain_id()
    }

    pub fn overlay_cidr(&self) -> &str {
        self.store.overlay_cidr()
    }

    pub fn server_root_pubkey(&self) -> Ed25519PublicKey {
        self.store.server_root_pubkey()
    }

    /// Initializes the personal owner account and issues an initial personal `login` access key.
    pub fn bootstrap_owner(
        &self,
        username: &str,
        password: &str,
        now_ts: i64,
    ) -> Result<(AccountRecord, LoginResponse), ServerError> {
        let account = self.store.create_account(username, password, now_ts)?;
        let (key_rec, raw_key) = self.store.insert_access_key(
            AccessKeyKind::Login,
            &account.id,
            "owner-primary",
            None,
            None,
            &Capability::all(),
            None,
            None,
            now_ts,
        )?;
        let resp = LoginResponse {
            account_id: account.id.clone(),
            username: account.username.clone(),
            key_id: key_rec.id,
            access_key: raw_key,
            domain_id: self.domain_id().to_string(),
            server_root_pubkey: self.server_root_pubkey(),
        };
        Ok((account, resp))
    }

    /// Step 1 of password login: fetch account record under lock so Argon2 verification can run
    /// on a blocking threadpool without holding the global `ControlEngine` mutex.
    pub fn begin_password_login(&self, username: &str) -> Result<AccountRecord, ServerError> {
        let Some(account) = self.store.get_account_by_username(username)? else {
            return Err(ServerError::InvalidCredentials);
        };
        if account.status != "active" {
            return Err(ServerError::AccountDisabled);
        }
        Ok(account)
    }

    /// Step 2 of password login: mint a personal `login` access key after password verification.
    pub fn complete_password_login(
        &self,
        account: &AccountRecord,
        label_raw: &str,
        now_ts: i64,
    ) -> Result<LoginResponse, ServerError> {
        let label = if label_raw.trim().is_empty() {
            "password-login"
        } else {
            label_raw.trim()
        };
        let (key_rec, raw_key) = self.store.insert_access_key(
            AccessKeyKind::Login,
            &account.id,
            label,
            None,
            None,
            &Capability::all(),
            None,
            None,
            now_ts,
        )?;
        self.store.record_audit(
            now_ts,
            "login",
            Some(&account.id),
            Some(&key_rec.id),
            None,
            None,
            None,
            None,
            Some("password login issued personal access key"),
        )?;
        Ok(LoginResponse {
            account_id: account.id.clone(),
            username: account.username.clone(),
            key_id: key_rec.id,
            access_key: raw_key,
            domain_id: self.domain_id().to_string(),
            server_root_pubkey: self.server_root_pubkey(),
        })
    }

    /// Login Method 1: verify username + password and mint a personal `login` access key.
    pub fn login_with_password(
        &self,
        req: &LoginRequest,
        now_ts: i64,
    ) -> Result<LoginResponse, ServerError> {
        let account = self.begin_password_login(&req.username)?;
        if !verify_password(&req.password, &account.password_hash) {
            return Err(ServerError::InvalidCredentials);
        }
        self.complete_password_login(&account, &req.label, now_ts)
    }

    /// Creates a `login`, `join`, or `share` access key with optional group/asset/capability narrowing.
    #[allow(clippy::too_many_arguments)]
    pub fn create_access_key(
        &self,
        kind: AccessKeyKind,
        account_id: &str,
        label: &str,
        scope_group_id: Option<&str>,
        scope_asset_ids: Option<&[String]>,
        caps_mask: &CapabilitySet,
        max_uses: Option<i64>,
        expires_at: Option<i64>,
        now_ts: i64,
    ) -> Result<(AccessKeyRecord, String), ServerError> {
        let Some(acc) = self.store.get_account(account_id)? else {
            return Err(ServerError::InvalidCredentials);
        };
        if acc.status != "active" {
            return Err(ServerError::AccountDisabled);
        }
        self.store.insert_access_key(
            kind,
            account_id,
            label,
            scope_group_id,
            scope_asset_ids,
            caps_mask,
            max_uses,
            expires_at,
            now_ts,
        )
    }

    /// Login Method 2: validate a raw access key directly (used by apps, `moralink`, AI agents, and join).
    pub fn authenticate_access_key(
        &self,
        raw_key: &str,
        now_ts: i64,
    ) -> Result<(AccessKeyRecord, AccountRecord), ServerError> {
        let Some(key) = self.store.get_access_key_by_raw(raw_key)? else {
            return Err(ServerError::InvalidAccessKey);
        };
        if key.revoked {
            return Err(ServerError::InvalidAccessKey);
        }
        if let Some(exp) = key.expires_at
            && now_ts > exp
        {
            return Err(ServerError::InvalidAccessKey);
        }
        if let Some(max_uses) = key.max_uses
            && key.used_count >= max_uses
        {
            return Err(ServerError::InvalidAccessKey);
        }
        let Some(account) = self.store.get_account(&key.account_id)? else {
            return Err(ServerError::InvalidAccessKey);
        };
        if account.status != "active" {
            return Err(ServerError::AccountDisabled);
        }
        Ok((key, account))
    }

    /// Unattended node onboarding via a `join` access key (`astmora-node join <key>`).
    pub fn join_node(
        &self,
        req: &JoinNodeRequest,
        now_ts: i64,
    ) -> Result<JoinNodeResponse, ServerError> {
        let (key, account) = self.authenticate_access_key(&req.join_key, now_ts)?;
        if key.kind != AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind { expected: "join" });
        }

        let node_id = req.ed25519_pub.node_id();
        let node = match self.store.get_node(&node_id)? {
            Some(existing) if existing.owner_id == account.id => {
                // Upgrade an existing controller-only placeholder node (auto-created by
                // `ensure_controller_node` with name="controller", platform="linux") or
                // re-joining node cleanly in place.
                self.store.update_node_identity_meta(
                    &node_id,
                    req.x25519_pub,
                    &req.name,
                    req.platform,
                    now_ts,
                )?
            }
            Some(_) => {
                return Err(ServerError::AccessDenied {
                    code: DenyCode::Unauthorized,
                    reason: "node key is already registered to a different account".into(),
                });
            }
            None => self.store.insert_node(
                req.ed25519_pub,
                req.x25519_pub,
                &account.id,
                &req.name,
                req.platform,
                now_ts,
            )?,
        };
        self.store.increment_access_key_uses(&key.id)?;

        let asset = match self.store.get_primary_asset_for_node(&node.id)? {
            Some(existing) if existing.owner_id == account.id => self
                .store
                .update_primary_asset_meta(&existing.id, req.asset_kind, &req.name, &req.actions)?,
            _ => self.store.insert_asset(
                &account.id,
                req.asset_kind,
                &req.name,
                "",
                Some(node.id),
                true,
                None,
                None,
                PortProtocol::Tcp,
                &req.actions,
                &[],
                now_ts,
            )?,
        };

        if let Some(group_id) = key.scope_group_id.as_deref() {
            self.store
                .attach_asset_to_group(group_id, &asset.id, &key.caps_mask)?;
        }

        self.store.record_audit(
            now_ts,
            "join",
            Some(&account.id),
            Some(&key.id),
            Some(&node.id),
            None,
            Some(&asset.id),
            Some(&key.caps_mask),
            Some("node joined personal network"),
        )?;

        Ok(JoinNodeResponse {
            node_id: node.id,
            node_code: node.node_code,
            primary_asset_id: asset.id,
            virtual_ip: node.virtual_ip.unwrap_or_default(),
            overlay_cidr: Some(self.overlay_cidr().to_string()),
            domain_id: self.domain_id().to_string(),
            server_root_pubkey: self.server_root_pubkey(),
        })
    }

    /// Registers an unregistered service/external asset (MySQL, Redis, Postgres, HTTP, TCP)
    /// or IoT/plugin asset.
    ///
    /// `connector_node_id == Some(node)` routes through that terminal node acting as an intranet
    /// `Connector`; `connector_node_id == None` records the asset directly in the Server catalog
    /// (reachable directly by or via the Server).
    #[allow(clippy::too_many_arguments)]
    pub fn register_external_asset(
        &self,
        owner_id: &str,
        connector_node_id: Option<NodeId>,
        kind: AssetKind,
        name: &str,
        alias: &str,
        target_host: Option<&str>,
        target_port: Option<u16>,
        target_proto: PortProtocol,
        actions: &[ActionSpec],
        tags: &[String],
        now_ts: i64,
    ) -> Result<AssetRecord, ServerError> {
        if let Some(host_node_id) = connector_node_id {
            let Some(host_node) = self.store.get_node(&host_node_id)? else {
                return Err(ServerError::NodeNotFound(host_node_id.to_string()));
            };
            if host_node.owner_id != owner_id {
                return Err(ServerError::AccessDenied {
                    code: DenyCode::Unauthorized,
                    reason: "connector node belongs to another account".into(),
                });
            }
        }
        let resolved_port = target_port.or_else(|| kind.default_port());
        let resolved_host = if resolved_port.is_some() {
            Some(target_host.unwrap_or("127.0.0.1"))
        } else {
            target_host
        };
        self.store.insert_asset(
            owner_id,
            kind,
            name,
            alias,
            connector_node_id,
            false,
            resolved_host,
            resolved_port,
            target_proto,
            actions,
            tags,
            now_ts,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_asset(
        &self,
        owner_id: &str,
        asset_id: &str,
        name: Option<&str>,
        alias: Option<&str>,
        tags: Option<&[String]>,
        target_host: Option<Option<&str>>,
        target_port: Option<Option<u16>>,
        connector_node_id: Option<Option<NodeId>>,
        now_ts: i64,
    ) -> Result<AssetRecord, ServerError> {
        if let Some(Some(host_node_id)) = connector_node_id {
            let Some(host_node) = self.store.get_node(&host_node_id)? else {
                return Err(ServerError::NodeNotFound(host_node_id.to_string()));
            };
            if host_node.owner_id != owner_id {
                return Err(ServerError::AccessDenied {
                    code: DenyCode::Unauthorized,
                    reason: "connector node belongs to another account".into(),
                });
            }
        }
        let updated = self.store.update_asset(
            owner_id,
            asset_id,
            name,
            alias,
            tags,
            target_host,
            target_port,
            connector_node_id,
        )?;
        let _ = self.store.record_audit(
            now_ts,
            "asset.update",
            Some(owner_id),
            None,
            None,
            updated.host_node_id.as_ref(),
            Some(&updated.id),
            None,
            Some(&format!(
                "name={} alias={} tags={}",
                updated.name,
                updated.alias,
                updated.tags.join(",")
            )),
        );
        Ok(updated)
    }

    pub fn delete_asset(
        &self,
        owner_id: &str,
        asset_id: &str,
        now_ts: i64,
    ) -> Result<(AssetRecord, Option<NodeId>), ServerError> {
        let (deleted, deleted_node_id) = self.store.delete_asset(owner_id, asset_id)?;
        let _ = self.store.record_audit(
            now_ts,
            "asset.delete",
            Some(owner_id),
            None,
            None,
            deleted_node_id.as_ref(),
            Some(&deleted.id),
            None,
            Some(&format!(
                "kind={} name={} primary_node={}",
                deleted.kind.as_str(),
                deleted.name,
                deleted.is_primary_node
            )),
        );
        Ok((deleted, deleted_node_id))
    }

    pub fn create_group(
        &self,
        owner_id: &str,
        name: &str,
        topology: GroupTopology,
        default_caps: &CapabilitySet,
        now_ts: i64,
    ) -> Result<GroupRecord, ServerError> {
        self.create_group_with_meta(owner_id, name, topology, default_caps, "", "", 0, now_ts)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_group_with_meta(
        &self,
        owner_id: &str,
        name: &str,
        topology: GroupTopology,
        default_caps: &CapabilitySet,
        color: &str,
        description: &str,
        sort_order: i64,
        now_ts: i64,
    ) -> Result<GroupRecord, ServerError> {
        let grp = self.store.create_group_with_meta(
            owner_id,
            name,
            topology,
            default_caps,
            color,
            description,
            sort_order,
            now_ts,
        )?;
        let _ = self.store.record_audit(
            now_ts,
            "group.create",
            Some(owner_id),
            None,
            None,
            None,
            None,
            None,
            Some(&format!("group={} name={} topology={}", grp.id, grp.name, grp.topology.as_str())),
        );
        Ok(grp)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_group(
        &self,
        owner_id: &str,
        group_id: &str,
        name: Option<&str>,
        topology: Option<GroupTopology>,
        color: Option<&str>,
        description: Option<&str>,
        sort_order: Option<i64>,
        now_ts: i64,
    ) -> Result<GroupRecord, ServerError> {
        let grp = self.store.update_group(
            owner_id,
            group_id,
            name,
            topology,
            color,
            description,
            sort_order,
        )?;
        let _ = self.store.record_audit(
            now_ts,
            "group.update",
            Some(owner_id),
            None,
            None,
            None,
            None,
            None,
            Some(&format!("group={} name={} topology={}", grp.id, grp.name, grp.topology.as_str())),
        );
        Ok(grp)
    }

    pub fn delete_group(
        &self,
        owner_id: &str,
        group_id: &str,
        now_ts: i64,
    ) -> Result<(GroupRecord, Vec<RevokePush>), ServerError> {
        let (grp, revoked_key_ids) = self.store.delete_group(owner_id, group_id)?;
        let reason = format!("scope group `{}` ({}) deleted", grp.name, grp.id);
        let mut pushes = Vec::with_capacity(revoked_key_ids.len());
        for key_id in revoked_key_ids {
            let _ = self.store.record_audit(
                now_ts,
                "revoke",
                Some(owner_id),
                Some(&key_id),
                None,
                None,
                None,
                None,
                Some(&reason),
            );
            pushes.push(RevokePush {
                target: RevokeTarget::AccessKey(key_id),
                reason: reason.clone(),
                ts: now_ts,
            });
        }
        let _ = self.store.record_audit(
            now_ts,
            "group.delete",
            Some(owner_id),
            None,
            None,
            None,
            None,
            None,
            Some(&format!("group={} name={}", grp.id, grp.name)),
        );
        Ok((grp, pushes))
    }

    pub fn validate_owned_asset_ids(
        &self,
        owner_id: &str,
        asset_ids: &[String],
    ) -> Result<Vec<String>, ServerError> {
        let mut validated = Vec::new();
        let mut seen = HashSet::new();
        for raw_aid in asset_ids {
            let aid = raw_aid.trim();
            if aid.is_empty() || !seen.insert(aid.to_string()) {
                continue;
            }
            let Some(asset) = self.store.get_asset(aid)? else {
                return Err(ServerError::AssetNotFound(aid.to_string()));
            };
            if asset.owner_id != owner_id {
                return Err(ServerError::AssetNotFound(aid.to_string()));
            }
            validated.push(aid.to_string());
        }
        Ok(validated)
    }

    pub fn validate_owned_group_ids(
        &self,
        owner_id: &str,
        group_ids: &[String],
    ) -> Result<Vec<String>, ServerError> {
        let mut validated = Vec::new();
        let mut seen = HashSet::new();
        for raw_gid in group_ids {
            let gid = raw_gid.trim();
            if gid.is_empty() || !seen.insert(gid.to_string()) {
                continue;
            }
            let Some(grp) = self.store.get_group(gid)? else {
                return Err(ServerError::GroupNotFound(gid.to_string()));
            };
            if grp.owner_id != owner_id {
                return Err(ServerError::GroupNotFound(gid.to_string()));
            }
            validated.push(gid.to_string());
        }
        Ok(validated)
    }

    pub fn attach_asset_to_group(
        &self,
        group_id: &str,
        asset_id: &str,
        caps_mask: &CapabilitySet,
    ) -> Result<(), ServerError> {
        self.store
            .attach_asset_to_group(group_id, asset_id, caps_mask)
    }

    pub fn attach_assets_to_group_owned(
        &self,
        owner_id: &str,
        group_id: &str,
        asset_ids: &[String],
        caps_mask: &CapabilitySet,
        now_ts: i64,
    ) -> Result<usize, ServerError> {
        let Some(grp) = self.store.get_group(group_id)? else {
            return Err(ServerError::GroupNotFound(group_id.to_string()));
        };
        if grp.owner_id != owner_id {
            return Err(ServerError::GroupNotFound(group_id.to_string()));
        }
        let validated_ids = self.validate_owned_asset_ids(owner_id, asset_ids)?;
        for aid in &validated_ids {
            self.store.attach_asset_to_group(group_id, aid, caps_mask)?;
        }
        let attached = validated_ids.len();
        if attached > 0 {
            let _ = self.store.record_audit(
                now_ts,
                "group.attach",
                Some(owner_id),
                None,
                None,
                None,
                validated_ids.first().map(String::as_str),
                None,
                Some(&format!("group={} count={attached}", grp.id)),
            );
        }
        Ok(attached)
    }

    pub fn detach_asset_from_group(
        &self,
        owner_id: &str,
        group_id: &str,
        asset_id: &str,
        now_ts: i64,
    ) -> Result<(), ServerError> {
        self.store
            .detach_asset_from_group(owner_id, group_id, asset_id)?;
        let _ = self.store.record_audit(
            now_ts,
            "group.detach",
            Some(owner_id),
            None,
            None,
            None,
            Some(asset_id),
            None,
            Some(&format!("group={group_id} asset={asset_id}")),
        );
        Ok(())
    }

    pub fn set_asset_groups(
        &self,
        owner_id: &str,
        asset_id: &str,
        group_ids: &[String],
        default_caps: &CapabilitySet,
        now_ts: i64,
    ) -> Result<Vec<String>, ServerError> {
        let updated = self
            .store
            .set_asset_groups(owner_id, asset_id, group_ids, default_caps)?;
        let _ = self.store.record_audit(
            now_ts,
            "asset.set_groups",
            Some(owner_id),
            None,
            None,
            None,
            Some(asset_id),
            None,
            Some(&format!("groups={}", updated.join(","))),
        );
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_link_rule(
        &self,
        priority: i32,
        src: LinkPrincipal,
        dst: LinkDestination,
        direction: LinkDirection,
        caps: CapabilitySet,
        targets: Vec<TargetRule>,
        effect: RuleEffect,
    ) -> Result<LinkRule, ServerError> {
        let rule = LinkRule {
            id: format!("rul_{}", Uuid::now_v7().simple()),
            priority,
            src,
            dst,
            direction,
            caps,
            targets,
            effect,
            enabled: true,
        };
        self.store.insert_link_rule(&rule)?;
        Ok(rule)
    }

    /// Creates a link rule after verifying that both `src` and `dst` exist and belong to `owner_id`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_link_rule_owned(
        &self,
        owner_id: &str,
        priority: i32,
        src: LinkPrincipal,
        dst: LinkDestination,
        direction: LinkDirection,
        caps: CapabilitySet,
        targets: Vec<TargetRule>,
        effect: RuleEffect,
    ) -> Result<LinkRule, ServerError> {
        match &src {
            LinkPrincipal::Node(node_id) => {
                let Some(node) = self.store.get_node(node_id)? else {
                    return Err(ServerError::NodeNotFound(node_id.to_string()));
                };
                if node.owner_id != owner_id {
                    return Err(ServerError::AccessDenied {
                        code: DenyCode::Unauthorized,
                        reason: "source node belongs to another account".into(),
                    });
                }
            }
            LinkPrincipal::Group(group_id) => {
                let Some(grp) = self.store.get_group(group_id)? else {
                    return Err(ServerError::GroupNotFound(group_id.clone()));
                };
                if grp.owner_id != owner_id {
                    return Err(ServerError::AccessDenied {
                        code: DenyCode::Unauthorized,
                        reason: "source group belongs to another account".into(),
                    });
                }
            }
        }
        match &dst {
            LinkDestination::Node(node_id) => {
                let Some(node) = self.store.get_node(node_id)? else {
                    return Err(ServerError::NodeNotFound(node_id.to_string()));
                };
                if node.owner_id != owner_id {
                    return Err(ServerError::AccessDenied {
                        code: DenyCode::Unauthorized,
                        reason: "destination node belongs to another account".into(),
                    });
                }
            }
            LinkDestination::Asset(asset_id) => {
                let Some(asset) = self.store.get_asset(asset_id)? else {
                    return Err(ServerError::AssetNotFound(asset_id.clone()));
                };
                if asset.owner_id != owner_id {
                    return Err(ServerError::AccessDenied {
                        code: DenyCode::Unauthorized,
                        reason: "destination asset belongs to another account".into(),
                    });
                }
            }
            LinkDestination::Group(group_id) => {
                let Some(grp) = self.store.get_group(group_id)? else {
                    return Err(ServerError::GroupNotFound(group_id.clone()));
                };
                if grp.owner_id != owner_id {
                    return Err(ServerError::AccessDenied {
                        code: DenyCode::Unauthorized,
                        reason: "destination group belongs to another account".into(),
                    });
                }
            }
        }
        self.add_link_rule(priority, src, dst, direction, caps, targets, effect)
    }

    /// Lists all personal assets visible to a `login` or `share` access key.
    pub fn list_visible_assets(
        &self,
        raw_key: &str,
        now_ts: i64,
    ) -> Result<Vec<AssetSummary>, ServerError> {
        let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            });
        }
        let all_assets = self.store.list_assets_by_owner(&account.id)?;
        let mut out = Vec::new();
        for asset in all_assets {
            let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
            if !key_covers_asset(&key, &asset.id, &groups_with_caps) {
                continue;
            }
            let (
                host_node_id,
                host_node_code,
                host_platform,
                online,
                virtual_ip,
                advertise_exit,
                advertise_routes,
            ) = match asset.host_node_id {
                Some(nid) => {
                    let Some(host_node) = self.store.get_node(&nid)? else {
                        continue;
                    };
                    if host_node.status != "active" {
                        continue;
                    }
                    let is_online =
                        host_node.last_seen_at > 0 && (now_ts - host_node.last_seen_at) <= 90;
                    (
                        Some(host_node.id),
                        Some(host_node.node_code),
                        Some(host_node.platform),
                        is_online,
                        host_node.virtual_ip,
                        asset.is_primary_node && host_node.advertise_exit,
                        if asset.is_primary_node {
                            host_node.advertise_routes
                        } else {
                            Vec::new()
                        },
                    )
                }
                // Unregistered service asset directly managed/reachable via the Server.
                None => (None, None, None, true, None, false, Vec::new()),
            };
            let group_names = groups_with_caps
                .iter()
                .map(|(g, _)| g.name.clone())
                .collect();
            out.push(AssetSummary {
                id: asset.id,
                kind: asset.kind,
                name: asset.name,
                alias: asset.alias,
                host_node_id,
                host_node_code,
                host_platform,
                is_primary_node: asset.is_primary_node,
                online,
                virtual_ip,
                target_host: asset.target_host,
                target_port: asset.target_port,
                target_proto: asset.target_proto,
                actions: asset.actions,
                tags: asset.tags,
                groups: group_names,
                advertise_exit,
                advertise_routes,
                acp_agents: Vec::new(),
                effective_caps: key.caps_mask.clone(),
            });
        }
        Ok(out)
    }

    /// Lists all active primary terminal nodes owned by `owner_id` so authenticated nodes can
    /// populate their L3 `TunRouter` peer VIP table automatically.
    pub fn list_owner_primary_node_assets(
        &self,
        owner_id: &str,
        now_ts: i64,
    ) -> Result<Vec<AssetSummary>, ServerError> {
        Ok(self
            .list_owner_primary_node_assets_with_groups(owner_id, now_ts)?
            .into_iter()
            .map(|(asset, _)| asset)
            .collect())
    }

    /// Lists all active node-backed assets owned by `owner_id` together with each asset's attached
    /// groups so WS catalog pushers can filter snapshots per access key (`key_covers_asset`).
    pub fn list_owner_primary_node_assets_with_groups(
        &self,
        owner_id: &str,
        now_ts: i64,
    ) -> Result<Vec<(AssetSummary, Vec<(GroupRecord, CapabilitySet)>)>, ServerError> {
        let all_assets = self.store.list_assets_by_owner(owner_id)?;
        let mut out = Vec::new();
        for asset in all_assets {
            let Some(nid) = asset.host_node_id else {
                continue;
            };
            let Some(host_node) = self.store.get_node(&nid)? else {
                continue;
            };
            if host_node.status != "active" {
                continue;
            }
            let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
            let is_online = host_node.last_seen_at > 0 && (now_ts - host_node.last_seen_at) <= 90;
            out.push((
                AssetSummary {
                    id: asset.id,
                    kind: asset.kind,
                    name: asset.name,
                    alias: asset.alias,
                    host_node_id: Some(host_node.id),
                    host_node_code: Some(host_node.node_code),
                    host_platform: Some(host_node.platform),
                    is_primary_node: asset.is_primary_node,
                    online: is_online,
                    virtual_ip: host_node.virtual_ip,
                    target_host: asset.target_host,
                    target_port: asset.target_port,
                    target_proto: asset.target_proto,
                    actions: asset.actions,
                    tags: asset.tags,
                    groups: vec![],
                    advertise_exit: asset.is_primary_node && host_node.advertise_exit,
                    advertise_routes: if asset.is_primary_node {
                        host_node.advertise_routes
                    } else {
                        Vec::new()
                    },
                    acp_agents: Vec::new(),
                    effective_caps: Capability::all(),
                },
                groups_with_caps,
            ));
        }
        Ok(out)
    }

    /// Path 1: Human or AI controller connecting to a personal asset (phone/desktop/server/MySQL/Redis/IoT).
    #[allow(clippy::too_many_arguments)]
    pub fn authorize_asset_connect(
        &self,
        raw_key: &str,
        src_node_id: NodeId,
        asset_id: &str,
        requested_caps: &CapabilitySet,
        requested_targets: &[TargetRule],
        session_id: u64,
        now_ts: i64,
    ) -> Result<IssuedGrant, ServerError> {
        let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            });
        }

        let src_node = self.require_active_node(&src_node_id)?;
        let asset = self.require_active_asset(asset_id)?;
        let (dst_node_id, dst_ed25519_pub, dst_x25519_pub) = match asset.host_node_id {
            Some(connector_id) => {
                let dst = self.require_active_node(&connector_id)?;
                (dst.id, dst.ed25519_pub, dst.x25519_pub)
            }
            None => {
                let sk = self.store.server_key();
                (sk.node_id(), sk.ed25519_public(), sk.x25519_public())
            }
        };

        if asset.owner_id != account.id {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                Some(&src_node.id),
                Some(&dst_node_id),
                Some(&asset.id),
                DenyCode::Unauthorized,
                "asset belongs to a different account",
            );
        }

        let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
        if !key_covers_asset(&key, &asset.id, &groups_with_caps) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                Some(&src_node.id),
                Some(&dst_node_id),
                Some(&asset.id),
                DenyCode::ScopeRestricted,
                "access key scope does not include target asset",
            );
        }

        let effective_caps = requested_caps.restrict_to(&key.caps_mask);
        if effective_caps.is_empty() {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                Some(&src_node.id),
                Some(&dst_node_id),
                Some(&asset.id),
                DenyCode::EmptyCapabilities,
                "requested capabilities are not permitted by this access key",
            );
        }

        let allowed_targets = resolve_asset_targets(&asset, &effective_caps, requested_targets)?;
        if !requested_targets.is_empty() && allowed_targets.is_empty() {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                Some(&src_node.id),
                Some(&dst_node_id),
                Some(&asset.id),
                DenyCode::TargetNotAllowed,
                "requested host/port exceeds asset target lock",
            );
        }

        if key.kind == AccessKeyKind::Share {
            self.store.increment_access_key_uses(&key.id)?;
        }

        self.mint_grant(
            &src_node,
            dst_node_id,
            dst_ed25519_pub,
            dst_x25519_pub,
            Some(account.id.clone()),
            Some(key.id.clone()),
            Some(asset.id.clone()),
            effective_caps,
            allowed_targets,
            session_id,
            now_ts,
        )
    }

    /// Path 2: Device-to-device interconnection (explicit one-way/bidirectional `link_rules`
    /// or shared `GroupTopology::Mesh` interconnect group; Default Deny otherwise).
    #[allow(clippy::too_many_arguments)]
    pub fn authorize_node_interconnect(
        &self,
        src_node_id: NodeId,
        dst_node_id: NodeId,
        target_asset_id: Option<&str>,
        requested_caps: &CapabilitySet,
        requested_targets: &[TargetRule],
        session_id: u64,
        now_ts: i64,
    ) -> Result<IssuedGrant, ServerError> {
        let src_node = self.require_active_node(&src_node_id)?;
        let dst_node = self.require_active_node(&dst_node_id)?;

        if src_node.owner_id != dst_node.owner_id {
            return self.deny_with_audit(
                now_ts,
                Some(&src_node.owner_id),
                None,
                Some(&src_node.id),
                Some(&dst_node.id),
                target_asset_id,
                DenyCode::Unauthorized,
                "cross-account node interconnection is not permitted",
            );
        }

        let src_primary = self.store.get_primary_asset_for_node(&src_node.id)?;
        let dst_asset = match target_asset_id {
            Some(ast_id) => {
                let a = self.require_active_asset(ast_id)?;
                if a.owner_id != src_node.owner_id {
                    return self.deny_with_audit(
                        now_ts,
                        Some(&src_node.owner_id),
                        None,
                        Some(&src_node.id),
                        Some(&dst_node.id),
                        Some(&a.id),
                        DenyCode::Unauthorized,
                        "target asset belongs to a different account",
                    );
                }
                if a.host_node_id != Some(dst_node.id) {
                    return self.deny_with_audit(
                        now_ts,
                        Some(&src_node.owner_id),
                        None,
                        Some(&src_node.id),
                        Some(&dst_node.id),
                        Some(&a.id),
                        DenyCode::AssetNotFound,
                        "target asset is not hosted by destination node",
                    );
                }
                Some(a)
            }
            None => self.store.get_primary_asset_for_node(&dst_node.id)?,
        };

        let src_groups = match &src_primary {
            Some(a) => self.store.list_groups_for_asset(&a.id)?,
            None => Vec::new(),
        };
        let dst_groups = match &dst_asset {
            Some(a) => self.store.list_groups_for_asset(&a.id)?,
            None => Vec::new(),
        };
        let src_group_ids: HashSet<&str> = src_groups.iter().map(|(g, _)| g.id.as_str()).collect();
        let dst_group_ids: HashSet<&str> = dst_groups.iter().map(|(g, _)| g.id.as_str()).collect();

        let rules = self.store.list_enabled_link_rules()?;
        let mut allowed_caps = CapabilitySet::new();
        let mut rule_targets: Vec<TargetRule> = Vec::new();
        let mut matched_any_allow = false;

        for rule in &rules {
            let matches_forward = principal_matches(&rule.src, &src_node.id, &src_group_ids)
                && destination_matches(
                    &rule.dst,
                    &dst_node.id,
                    dst_asset.as_ref().map(|a| a.id.as_str()),
                    &dst_group_ids,
                );
            let matches_reverse = rule.direction == LinkDirection::Bidirectional
                && reverse_destination_matches_src(&rule.dst, &src_node.id, &src_group_ids)
                && principal_matches(&rule.src, &dst_node.id, &dst_group_ids);

            if !matches_forward && !matches_reverse {
                continue;
            }

            if rule.effect == RuleEffect::Deny {
                return self.deny_with_audit(
                    now_ts,
                    Some(&src_node.owner_id),
                    None,
                    Some(&src_node.id),
                    Some(&dst_node.id),
                    dst_asset.as_ref().map(|a| a.id.as_str()),
                    DenyCode::ExplicitDeny,
                    &format!("blocked by explicit deny link rule {}", rule.id),
                );
            }

            matched_any_allow = true;
            allowed_caps = allowed_caps.union(&rule.caps);
            for t in &rule.targets {
                if !rule_targets.contains(t) {
                    rule_targets.push(t.clone());
                }
            }
        }

        // Check shared interconnect groups (`GroupTopology::Mesh`).
        for (sg, s_caps) in &src_groups {
            if sg.topology != GroupTopology::Mesh {
                continue;
            }
            if let Some((_, d_caps)) = dst_groups.iter().find(|(dg, _)| dg.id == sg.id) {
                let mesh_caps = sg.default_caps.intersect(s_caps).intersect(d_caps);
                if !mesh_caps.is_empty() {
                    matched_any_allow = true;
                    allowed_caps = allowed_caps.union(&mesh_caps);
                }
            }
        }

        if !matched_any_allow {
            return self.deny_with_audit(
                now_ts,
                Some(&src_node.owner_id),
                None,
                Some(&src_node.id),
                Some(&dst_node.id),
                dst_asset.as_ref().map(|a| a.id.as_str()),
                DenyCode::NoMatchingRule,
                "no interconnect rule or shared mesh group permits this link",
            );
        }

        // When the destination node explicitly advertises itself as an exit node and the two
        // nodes are already authorized to interconnect via a Mesh group / Allow rule, permit
        // `Capability::ExitNode` so existing Mesh groups seamlessly support exit routing without
        // relaxing default-deny for unlinked peers.
        if dst_node.advertise_exit
            && (allowed_caps.contains(Capability::Tun)
                || allowed_caps.contains(Capability::PortForward))
        {
            allowed_caps.insert(Capability::ExitNode);
        }

        let effective_caps = requested_caps.restrict_to(&allowed_caps);
        if effective_caps.is_empty() {
            return self.deny_with_audit(
                now_ts,
                Some(&src_node.owner_id),
                None,
                Some(&src_node.id),
                Some(&dst_node.id),
                dst_asset.as_ref().map(|a| a.id.as_str()),
                DenyCode::EmptyCapabilities,
                "requested capabilities exceed interconnect rule allowance",
            );
        }

        let final_targets = resolve_interconnect_targets(
            dst_asset.as_ref(),
            &effective_caps,
            &rule_targets,
            requested_targets,
        )?;
        if (!requested_targets.is_empty() || !rule_targets.is_empty()) && final_targets.is_empty() {
            return self.deny_with_audit(
                now_ts,
                Some(&src_node.owner_id),
                None,
                Some(&src_node.id),
                Some(&dst_node.id),
                dst_asset.as_ref().map(|a| a.id.as_str()),
                DenyCode::TargetNotAllowed,
                "requested target/port is not permitted by interconnect rule",
            );
        }

        self.mint_grant(
            &src_node,
            dst_node.id,
            dst_node.ed25519_pub,
            dst_node.x25519_pub,
            None,
            None,
            dst_asset.as_ref().map(|a| a.id.clone()),
            effective_caps,
            final_targets,
            session_id,
            now_ts,
        )
    }

    /// Revokes an access key owned by `account_id` and emits an instant `RevokePush` for <1s
    /// heartbeat broadcast. Returns `AccessKeyNotFound` if the key does not exist or belongs to
    /// another account.
    pub fn revoke_access_key_for_account(
        &self,
        account_id: &str,
        key_id: &str,
        reason: &str,
        now_ts: i64,
    ) -> Result<RevokePush, ServerError> {
        let updated = self.store.revoke_access_key(account_id, key_id)?;
        if !updated {
            return Err(ServerError::AccessKeyNotFound(key_id.to_string()));
        }
        self.store.record_audit(
            now_ts,
            "revoke",
            Some(account_id),
            Some(key_id),
            None,
            None,
            None,
            None,
            Some(reason),
        )?;
        Ok(RevokePush {
            target: RevokeTarget::AccessKey(key_id.to_string()),
            reason: reason.to_string(),
            ts: now_ts,
        })
    }

    /// Revokes an access key and emits an instant `RevokePush` for <1s heartbeat broadcast.
    pub fn revoke_access_key(
        &self,
        key_id: &str,
        reason: &str,
        now_ts: i64,
    ) -> Result<RevokePush, ServerError> {
        let Some(rec) = self.store.get_access_key_by_id(key_id)? else {
            return Err(ServerError::AccessKeyNotFound(key_id.to_string()));
        };
        self.revoke_access_key_for_account(&rec.account_id, key_id, reason, now_ts)
    }

    /// Disables a node and emits an instant `RevokePush`.
    pub fn disable_node(
        &self,
        node_id: NodeId,
        reason: &str,
        now_ts: i64,
    ) -> Result<RevokePush, ServerError> {
        self.store.set_node_status(&node_id, "disabled")?;
        self.store.record_audit(
            now_ts,
            "revoke",
            None,
            None,
            Some(&node_id),
            None,
            None,
            None,
            Some(reason),
        )?;
        Ok(RevokePush {
            target: RevokeTarget::Node(node_id),
            reason: reason.to_string(),
            ts: now_ts,
        })
    }

    /// Disables an account and emits an instant `RevokePush`.
    pub fn disable_account(
        &self,
        account_id: &str,
        reason: &str,
        now_ts: i64,
    ) -> Result<RevokePush, ServerError> {
        self.store.set_account_status(account_id, "disabled")?;
        self.store.record_audit(
            now_ts,
            "revoke",
            Some(account_id),
            None,
            None,
            None,
            None,
            None,
            Some(reason),
        )?;
        Ok(RevokePush {
            target: RevokeTarget::Actor(account_id.to_string()),
            reason: reason.to_string(),
            ts: now_ts,
        })
    }

    /// Mints a fresh 5-minute zero-knowledge relay ticket for seamless active relay renewal.
    ///
    /// Verifies that both `src_node` and `dst_node` are active, belong to the same owner, AND that
    /// the caller holds either an active asset-covering access key (`login` / `share`) or an
    /// active node-interconnect policy (explicit allow rule or shared `GroupTopology::Mesh` group).
    pub fn renew_relay_ticket(
        &self,
        raw_key: Option<&str>,
        src_node_id: NodeId,
        dst_node_id: NodeId,
        session_id: u64,
        max_bps: u64,
        now_ts: i64,
    ) -> Result<SignedRelayTicket, ServerError> {
        let src_node = self.require_active_node(&src_node_id)?;
        let dst_node = self.require_active_node(&dst_node_id)?;
        if src_node.owner_id != dst_node.owner_id {
            return self.deny_with_audit(
                now_ts,
                Some(&src_node.owner_id),
                None,
                Some(&src_node_id),
                Some(&dst_node_id),
                None,
                DenyCode::Unauthorized,
                "cross-account relay ticket renewal is not permitted",
            );
        }

        let mut authorized = false;
        let mut deny_code = DenyCode::NoMatchingRule;
        let mut deny_reason = "no active interconnect rule, mesh group, or asset scope permits relay renewal";

        if let Some(k) = raw_key {
            let (key, account) = self.authenticate_access_key(k, now_ts)?;
            if key.kind == AccessKeyKind::Join {
                return Err(ServerError::WrongAccessKeyKind {
                    expected: "login or share",
                });
            }
            if account.id != dst_node.owner_id {
                return self.deny_with_audit(
                    now_ts,
                    Some(&account.id),
                    Some(&key.id),
                    Some(&src_node_id),
                    Some(&dst_node_id),
                    None,
                    DenyCode::Unauthorized,
                    "access key belongs to a different account than destination node",
                );
            }
            let owner_assets = self.store.list_assets_by_owner(&account.id)?;
            for asset in owner_assets {
                if asset.host_node_id != Some(dst_node_id) {
                    continue;
                }
                let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
                if key_covers_asset(&key, &asset.id, &groups_with_caps) {
                    authorized = true;
                    break;
                }
            }
            if !authorized && key.kind == AccessKeyKind::Share {
                deny_code = DenyCode::ScopeRestricted;
                deny_reason = "share access key scope does not cover destination node";
            } else if !authorized {
                // Login key on a node whose destination has no registered asset (or scoped login key):
                // check interconnect rules only if the login key itself is unrestricted.
                if key.scope_group_id.is_none() && key.scope_asset_ids.is_none() {
                    match self.check_nodes_interconnect(&src_node, &dst_node)? {
                        Ok(()) => authorized = true,
                        Err(code) => {
                            deny_code = code;
                            deny_reason = "node interconnect policy does not permit relay renewal";
                        }
                    }
                } else {
                    deny_code = DenyCode::ScopeRestricted;
                    deny_reason = "scoped access key does not cover destination node";
                }
            }
        } else {
            match self.check_nodes_interconnect(&src_node, &dst_node)? {
                Ok(()) => authorized = true,
                Err(code) => {
                    deny_code = code;
                    deny_reason = if code == DenyCode::ExplicitDeny {
                        "blocked by explicit deny link rule"
                    } else {
                        "no interconnect rule or shared mesh group permits relay renewal"
                    };
                }
            }
        }

        if !authorized {
            return self.deny_with_audit(
                now_ts,
                Some(&src_node.owner_id),
                None,
                Some(&src_node_id),
                Some(&dst_node_id),
                None,
                deny_code,
                deny_reason,
            );
        }

        let rt = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            session_id,
            src_node_id,
            dst_node_id,
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_RELAY_TICKET_TTL_SECS,
            max_bps,
        };
        Ok(SignedRelayTicket::sign(&rt, self.store.server_key())?)
    }

    fn check_nodes_interconnect(
        &self,
        src_node: &NodeRecord,
        dst_node: &NodeRecord,
    ) -> Result<Result<(), DenyCode>, ServerError> {
        if src_node.owner_id != dst_node.owner_id {
            return Ok(Err(DenyCode::Unauthorized));
        }
        let src_primary = self.store.get_primary_asset_for_node(&src_node.id)?;
        let src_groups = match &src_primary {
            Some(a) => self.store.list_groups_for_asset(&a.id)?,
            None => Vec::new(),
        };
        let src_group_ids: HashSet<&str> = src_groups.iter().map(|(g, _)| g.id.as_str()).collect();
        let rules = self.store.list_enabled_link_rules()?;

        // Candidate destination assets hosted on `dst_node` (primary + any service assets).
        // If `dst_node` has no assets yet, still evaluate node-level rules with `None`.
        let mut dst_candidates: Vec<Option<AssetRecord>> = self
            .store
            .list_assets_by_owner(&dst_node.owner_id)?
            .into_iter()
            .filter(|a| a.host_node_id == Some(dst_node.id))
            .collect::<Vec<_>>()
            .into_iter()
            .map(Some)
            .collect();
        if dst_candidates.is_empty() {
            dst_candidates.push(None);
        }

        let mut saw_explicit_deny = false;
        for dst_asset in &dst_candidates {
            let dst_groups = match dst_asset {
                Some(a) => self.store.list_groups_for_asset(&a.id)?,
                None => Vec::new(),
            };
            let dst_group_ids: HashSet<&str> =
                dst_groups.iter().map(|(g, _)| g.id.as_str()).collect();

            let mut explicit_deny = false;
            let mut matched_allow = false;
            for rule in &rules {
                let matches_forward = principal_matches(&rule.src, &src_node.id, &src_group_ids)
                    && destination_matches(
                        &rule.dst,
                        &dst_node.id,
                        dst_asset.as_ref().map(|a| a.id.as_str()),
                        &dst_group_ids,
                    );
                let matches_reverse = rule.direction == LinkDirection::Bidirectional
                    && reverse_destination_matches_src(&rule.dst, &src_node.id, &src_group_ids)
                    && principal_matches(&rule.src, &dst_node.id, &dst_group_ids);
                if !matches_forward && !matches_reverse {
                    continue;
                }
                if rule.effect == RuleEffect::Deny {
                    explicit_deny = true;
                    break;
                }
                if !rule.caps.is_empty() {
                    matched_allow = true;
                }
            }
            if explicit_deny {
                saw_explicit_deny = true;
                continue;
            }
            if !matched_allow {
                for (sg, s_caps) in &src_groups {
                    if sg.topology != GroupTopology::Mesh {
                        continue;
                    }
                    if let Some((_, d_caps)) = dst_groups.iter().find(|(dg, _)| dg.id == sg.id) {
                        let mesh_caps = sg.default_caps.intersect(s_caps).intersect(d_caps);
                        if !mesh_caps.is_empty() {
                            matched_allow = true;
                            break;
                        }
                    }
                }
            }
            if matched_allow {
                return Ok(Ok(()));
            }
        }
        Ok(Err(if saw_explicit_deny {
            DenyCode::ExplicitDeny
        } else {
            DenyCode::NoMatchingRule
        }))
    }

    /// Authorizes one Web-console action against the owner's access key and asset scope.
    /// The granted capability set is the key mask; the node still applies its local lock.
    pub fn authorize_console_invoke(
        &self,
        raw_key: &str,
        asset_id: &str,
        action: &str,
        now_ts: i64,
    ) -> Result<ConsoleInvokeAuth, ServerError> {
        let action = action.trim();
        if action.is_empty() || action.len() > 80 {
            return Err(ServerError::InvalidInput(
                "action name is empty or too long".into(),
            ));
        }
        let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            });
        }
        let asset = self.require_active_asset(asset_id)?;
        if asset.owner_id != account.id {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::Unauthorized,
                "asset belongs to a different account",
            );
        }
        let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
        if !key_covers_asset(&key, &asset.id, &groups_with_caps) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::ScopeRestricted,
                "access key scope does not include target asset",
            );
        }
        let Some(node_id) = asset.host_node_id else {
            return Err(ServerError::InvalidInput(
                "asset has no host node to control".into(),
            ));
        };
        let _dst = self.require_active_node(&node_id)?;
        let required = required_cap_for(&asset, action);
        if !key.caps_mask.satisfies(required) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                Some(&node_id),
                Some(&asset.id),
                DenyCode::EmptyCapabilities,
                "access key cannot run this action",
            );
        }
        Ok(ConsoleInvokeAuth {
            node_id,
            account_id: account.id,
            key_id: key.id,
            granted_caps: key.caps_mask,
        })
    }

    /// Authorizes remote ACP discovery / probing / execution against an online host node.
    pub fn authorize_console_acp(
        &self,
        raw_key: &str,
        asset_id: &str,
        required_cap: Capability,
        now_ts: i64,
    ) -> Result<ConsoleInvokeAuth, ServerError> {
        let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            });
        }
        let asset = self.require_active_asset(asset_id)?;
        if asset.owner_id != account.id {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::Unauthorized,
                "asset belongs to a different account",
            );
        }
        let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
        if !key_covers_asset(&key, &asset.id, &groups_with_caps) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::ScopeRestricted,
                "access key scope does not include target asset",
            );
        }
        let Some(node_id) = asset.host_node_id else {
            return Err(ServerError::InvalidInput(
                "asset has no host node for remote ACP".into(),
            ));
        };
        let _dst = self.require_active_node(&node_id)?;
        if !key.caps_mask.satisfies(required_cap) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                Some(&node_id),
                Some(&asset.id),
                DenyCode::EmptyCapabilities,
                "access key lacks required capability for remote ACP",
            );
        }
        Ok(ConsoleInvokeAuth {
            node_id,
            account_id: account.id,
            key_id: key.id,
            granted_caps: key.caps_mask,
        })
    }

    /// Authorizes a Web-console streaming session (`GET /ws/v1/assets/{asset_id}/stream`) and mints
    /// a strictly loopback-target-locked Ed25519 `CapabilityTicket` + `RelayTicket` for the Server
    /// to dial the target node's local MoraDesk WebSocket bridge (`127.0.0.1:<bridge_port>`) over
    /// `PeerLink Ch2 (PortForward)` with zero media decoding inside `astmora-server`.
    pub fn authorize_console_stream(
        &self,
        raw_key: &str,
        asset_id: &str,
        requested_bridge_port: Option<u16>,
        session_id: u64,
        now_ts: i64,
    ) -> Result<ConsoleStreamGrant, ServerError> {
        let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            });
        }
        let asset = self.require_active_asset(asset_id)?;
        if asset.owner_id != account.id {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::Unauthorized,
                "asset belongs to a different account",
            );
        }
        let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
        if !key_covers_asset(&key, &asset.id, &groups_with_caps) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::ScopeRestricted,
                "access key scope does not include target asset",
            );
        }
        let Some(dst_node_id) = asset.host_node_id else {
            return Err(ServerError::InvalidInput(
                "asset has no host node for streaming".into(),
            ));
        };
        let dst_node = self.require_active_node(&dst_node_id)?;
        if !key.caps_mask.satisfies(Capability::Observe) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                Some(&dst_node_id),
                Some(&asset.id),
                DenyCode::EmptyCapabilities,
                "access key lacks observe capability for streaming",
            );
        }

        let advertised_port = asset
            .actions
            .iter()
            .find(|s| s.name == "stream.moralink")
            .and_then(|s| s.params_schema.pointer("/properties/bridge_port/default"))
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
            .filter(|&p| p >= 1024);

        let bridge_port = match requested_bridge_port {
            Some(p) if p == astmora_control_proto::DEFAULT_LOCAL_API_PORT || advertised_port == Some(p) => p,
            _ => advertised_port.unwrap_or(astmora_control_proto::DEFAULT_LOCAL_API_PORT),
        };

        let mut caps = CapabilitySet::from_iter([Capability::Observe, Capability::PortForward]);
        if key.caps_mask.satisfies(Capability::Control) {
            caps.insert(Capability::Control);
        }
        let target_rule = TargetRule::local_port(PortProtocol::Tcp, bridge_port)
            .map_err(|e| ServerError::InvalidInput(e.to_string()))?;

        let sk = self.store.server_key();
        let src_node_id = sk.node_id();
        let ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_TICKET_TTL_SECS,
            src_node_id,
            src_pubkey: sk.ed25519_public(),
            actor_id: Some(account.id.clone()),
            key_id: Some(key.id.clone()),
            dst_node_id: dst_node.id,
            target_asset_id: Some(asset.id.clone()),
            caps: caps.clone(),
            allowed_targets: vec![target_rule],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&ticket, sk)?;

        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            session_id,
            src_node_id,
            dst_node_id: dst_node.id,
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_RELAY_TICKET_TTL_SECS,
            max_bps: 0,
        };
        let signed_relay_ticket = SignedRelayTicket::sign(&relay_ticket, sk)?;

        self.store.record_audit(
            now_ts,
            "console.stream",
            Some(&account.id),
            Some(&key.id),
            Some(&src_node_id),
            Some(&dst_node.id),
            Some(&asset.id),
            Some(&caps),
            Some(&format!("moralink internal bridge 127.0.0.1:{bridge_port}")),
        )?;

        Ok(ConsoleStreamGrant {
            account_id: account.id,
            key_id: key.id,
            bridge_port,
            grant: IssuedGrant {
                session_id,
                dst_node_id: dst_node.id,
                dst_ed25519_pub: dst_node.ed25519_pub,
                dst_x25519_pub: dst_node.x25519_pub,
                ticket,
                signed_ticket,
                signed_relay_ticket,
            },
        })
    }

    /// Authorizes generating a standard Windows `.rdp` connection file for an asset so pure Web
    /// browsers (especially Windows Edge/Chrome) can 1-click launch system `mstsc.exe`.
    pub fn authorize_console_rdp(
        &self,
        raw_key: &str,
        asset_id: &str,
        now_ts: i64,
    ) -> Result<ConsoleRdpInfo, ServerError> {
        let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            });
        }
        let asset = self.require_active_asset(asset_id)?;
        if asset.owner_id != account.id {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::Unauthorized,
                "asset belongs to a different account",
            );
        }
        let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
        if !key_covers_asset(&key, &asset.id, &groups_with_caps) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::ScopeRestricted,
                "access key scope does not include target asset",
            );
        }
        let can_rdp = key.caps_mask.satisfies(Capability::Rdp)
            || key.caps_mask.satisfies(Capability::Control)
            || key.caps_mask.satisfies(Capability::Observe);
        if !can_rdp {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::EmptyCapabilities,
                "access key lacks rdp/control capability",
            );
        }

        let default_host = if let Some(nid) = asset.host_node_id {
            let node = self.require_active_node(&nid)?;
            node.virtual_ip
                .filter(|s| !s.trim().is_empty())
                .or_else(|| asset.target_host.clone())
                .ok_or_else(|| {
                    ServerError::InvalidInput("target node has no virtual IP or host address".into())
                })?
        } else {
            asset
                .target_host
                .clone()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ServerError::InvalidInput("asset has no target host".into()))?
        };
        let default_port = asset.target_port.unwrap_or(3389);

        let _ = self.store.record_audit(
            now_ts,
            "console.rdp",
            Some(&account.id),
            Some(&key.id),
            None,
            asset.host_node_id.as_ref(),
            Some(&asset.id),
            Some(&key.caps_mask),
            Some(&format!("generated .rdp for {default_host}:{default_port}")),
        );

        Ok(ConsoleRdpInfo {
            account_id: account.id,
            key_id: key.id,
            asset_id: asset.id,
            asset_name: asset.name,
            host_node_id: asset.host_node_id,
            default_host,
            default_port,
        })
    }

    /// Authenticates a personal access key for account-scoped ops resources (e.g. reusable SSH credentials).
    pub fn authorize_console_ops_account(
        &self,
        raw_key: &str,
        now_ts: i64,
    ) -> Result<(AccountRecord, AccessKeyRecord), ServerError> {
        let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            });
        }
        Ok((account, key))
    }

    /// Authenticates a personal access key and verifies visibility/ownership of `asset_id` for ops
    /// workbenches (SSH / MySQL).
    pub fn authorize_console_ops_asset(
        &self,
        raw_key: &str,
        asset_id: &str,
        now_ts: i64,
    ) -> Result<(AccountRecord, AccessKeyRecord, AssetRecord), ServerError> {
        let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            });
        }
        let asset = self.require_active_asset(asset_id)?;
        if asset.owner_id != account.id {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::Unauthorized,
                "asset belongs to a different account",
            );
        }
        let groups_with_caps = self.store.list_groups_for_asset(&asset.id)?;
        if !key_covers_asset(&key, &asset.id, &groups_with_caps) {
            return self.deny_with_audit(
                now_ts,
                Some(&account.id),
                Some(&key.id),
                None,
                asset.host_node_id.as_ref(),
                Some(&asset.id),
                DenyCode::ScopeRestricted,
                "access key scope does not include target asset",
            );
        }
        Ok((account, key, asset))
    }

    /// Mints a target-locked `Capability::PortForward` ticket + `RelayTicket` so `astmora-server`
    /// can tunnel SSH / MySQL traffic to a node-backed asset over encrypted `PeerLink Ch2`.
    pub fn authorize_console_port_forward(
        &self,
        raw_key: &str,
        asset_id: &str,
        target_host: &str,
        target_port: u16,
        override_connector: Option<NodeId>,
        session_id: u64,
        now_ts: i64,
    ) -> Result<IssuedGrant, ServerError> {
        let (account, key, target_asset_id, saved_connector) = if asset_id == "ast_preview" {
            let (key, account) = self.authenticate_access_key(raw_key, now_ts)?;
            if key.kind != AccessKeyKind::Login {
                return Err(ServerError::WrongAccessKeyKind { expected: "login" });
            }
            (account, key, None, None)
        } else {
            let (account, key, asset) =
                self.authorize_console_ops_asset(raw_key, asset_id, now_ts)?;
            (account, key, Some(asset.id), asset.host_node_id)
        };
        let Some(dst_node_id) = override_connector.or(saved_connector) else {
            return Err(ServerError::InvalidInput(
                "asset has no host node for PeerLink port forwarding".into(),
            ));
        };
        let dst_node = self.require_active_node(&dst_node_id)?;
        if dst_node.owner_id != account.id {
            return Err(ServerError::AccessDenied {
                code: DenyCode::Unauthorized,
                reason: "proxy connector node does not belong to this account".into(),
            });
        }
        if target_port == 0 {
            return Err(ServerError::InvalidInput("target port must be > 0".into()));
        }

        let norm_host = target_host.trim();
        let target_rule = if norm_host.is_empty()
            || norm_host.eq_ignore_ascii_case("127.0.0.1")
            || norm_host.eq_ignore_ascii_case("localhost")
            || norm_host == "::1"
        {
            TargetRule::local_port(PortProtocol::Tcp, target_port)
        } else {
            TargetRule::endpoint(norm_host, PortProtocol::Tcp, target_port)
        }
        .map_err(|e| ServerError::InvalidInput(e.to_string()))?;

        let caps = CapabilitySet::from_iter([Capability::PortForward]);
        let sk = self.store.server_key();
        let src_node_id = sk.node_id();
        let ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_TICKET_TTL_SECS,
            src_node_id,
            src_pubkey: sk.ed25519_public(),
            actor_id: Some(account.id.clone()),
            key_id: Some(key.id.clone()),
            dst_node_id: dst_node.id,
            target_asset_id,
            caps: caps.clone(),
            allowed_targets: vec![target_rule],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&ticket, sk)?;

        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            session_id,
            src_node_id,
            dst_node_id: dst_node.id,
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_RELAY_TICKET_TTL_SECS,
            max_bps: 0,
        };
        let signed_relay_ticket = SignedRelayTicket::sign(&relay_ticket, sk)?;

        Ok(IssuedGrant {
            session_id,
            dst_node_id: dst_node.id,
            dst_ed25519_pub: dst_node.ed25519_pub,
            dst_x25519_pub: dst_node.x25519_pub,
            ticket,
            signed_ticket,
            signed_relay_ticket,
        })
    }

    /// Fast authorization check for reusing an already-established pooled Gateway `PeerLink`
    /// without re-signing Ed25519 tickets on every HTTP request.
    pub fn verify_gateway_node_forward(
        &self,
        owner_id: &str,
        dst_node_id: &NodeId,
        target_port: u16,
    ) -> Result<(), ServerError> {
        let dst_node = self.require_active_node(dst_node_id)?;
        if dst_node.owner_id != owner_id {
            return Err(ServerError::AccessDenied {
                code: DenyCode::Unauthorized,
                reason: "gateway route cannot forward to a node owned by another account".into(),
            });
        }
        if target_port == 0 {
            return Err(ServerError::InvalidInput("target port must be > 0".into()));
        }
        Ok(())
    }

    /// Mints a target-locked `Capability::PortForward` + `RelayTicket` for an owner-configured
    /// Lightweight Gateway route forwarding traffic over encrypted `PeerLink Ch2` into one of
    /// that owner's active online Link Nodes.
    pub fn authorize_gateway_node_forward(
        &self,
        owner_id: &str,
        dst_node_id: &NodeId,
        target_host: &str,
        target_port: u16,
        session_id: u64,
        now_ts: i64,
    ) -> Result<IssuedGrant, ServerError> {
        let dst_node = self.require_active_node(dst_node_id)?;
        if dst_node.owner_id != owner_id {
            return Err(ServerError::AccessDenied {
                code: DenyCode::Unauthorized,
                reason: "gateway route cannot forward to a node owned by another account".into(),
            });
        }
        if target_port == 0 {
            return Err(ServerError::InvalidInput("target port must be > 0".into()));
        }

        let norm_host = target_host.trim();
        let target_rule = if norm_host.is_empty()
            || norm_host.eq_ignore_ascii_case("127.0.0.1")
            || norm_host.eq_ignore_ascii_case("localhost")
            || norm_host == "::1"
        {
            TargetRule::local_port(PortProtocol::Tcp, target_port)
        } else {
            TargetRule::endpoint(norm_host, PortProtocol::Tcp, target_port)
        }
        .map_err(|e| ServerError::InvalidInput(e.to_string()))?;

        let caps = CapabilitySet::from_iter([Capability::PortForward]);
        let sk = self.store.server_key();
        let src_node_id = sk.node_id();
        let ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_TICKET_TTL_SECS,
            src_node_id,
            src_pubkey: sk.ed25519_public(),
            actor_id: Some(owner_id.to_owned()),
            key_id: None,
            dst_node_id: dst_node.id,
            target_asset_id: None,
            caps,
            allowed_targets: vec![target_rule],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&ticket, sk)?;

        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            session_id,
            src_node_id,
            dst_node_id: dst_node.id,
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_RELAY_TICKET_TTL_SECS,
            max_bps: 0,
        };
        let signed_relay_ticket = SignedRelayTicket::sign(&relay_ticket, sk)?;

        Ok(IssuedGrant {
            session_id,
            dst_node_id: dst_node.id,
            dst_ed25519_pub: dst_node.ed25519_pub,
            dst_x25519_pub: dst_node.x25519_pub,
            ticket,
            signed_ticket,
            signed_relay_ticket,
        })
    }

    fn require_active_node(&self, node_id: &NodeId) -> Result<NodeRecord, ServerError> {
        let Some(node) = self.store.get_node(node_id)? else {
            return Err(ServerError::NodeNotFound(node_id.to_string()));
        };
        if node.status != "active" {
            return Err(ServerError::NodeDisabled(node_id.to_string()));
        }
        Ok(node)
    }

    fn require_active_asset(&self, asset_id: &str) -> Result<AssetRecord, ServerError> {
        let Some(asset) = self.store.get_asset(asset_id)? else {
            return Err(ServerError::AssetNotFound(asset_id.to_string()));
        };
        if asset.status != "active" {
            return Err(ServerError::AssetDisabled(asset_id.to_string()));
        }
        Ok(asset)
    }

    #[allow(clippy::too_many_arguments)]
    fn mint_grant(
        &self,
        src_node: &NodeRecord,
        dst_node_id: NodeId,
        dst_ed25519_pub: Ed25519PublicKey,
        dst_x25519_pub: X25519PublicKey,
        actor_id: Option<String>,
        key_id: Option<String>,
        target_asset_id: Option<String>,
        caps: CapabilitySet,
        allowed_targets: Vec<TargetRule>,
        session_id: u64,
        now_ts: i64,
    ) -> Result<IssuedGrant, ServerError> {
        let ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_TICKET_TTL_SECS,
            src_node_id: src_node.id,
            src_pubkey: src_node.ed25519_pub,
            actor_id: actor_id.clone(),
            key_id: key_id.clone(),
            dst_node_id,
            target_asset_id: target_asset_id.clone(),
            caps: caps.clone(),
            allowed_targets,
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&ticket, self.store.server_key())?;

        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: self.domain_id().to_string(),
            session_id,
            src_node_id: src_node.id,
            dst_node_id,
            iss_ts: now_ts,
            exp_ts: now_ts + DEFAULT_RELAY_TICKET_TTL_SECS,
            max_bps: 0,
        };
        let signed_relay_ticket = SignedRelayTicket::sign(&relay_ticket, self.store.server_key())?;

        self.store.record_audit(
            now_ts,
            "connect_grant",
            actor_id.as_deref().or(Some(&src_node.owner_id)),
            key_id.as_deref(),
            Some(&src_node.id),
            Some(&dst_node_id),
            target_asset_id.as_deref(),
            Some(&caps),
            None,
        )?;

        Ok(IssuedGrant {
            session_id,
            dst_node_id,
            dst_ed25519_pub,
            dst_x25519_pub,
            ticket,
            signed_ticket,
            signed_relay_ticket,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn deny_with_audit<T>(
        &self,
        now_ts: i64,
        actor_id: Option<&str>,
        key_id: Option<&str>,
        src_node_id: Option<&NodeId>,
        dst_node_id: Option<&NodeId>,
        asset_id: Option<&str>,
        code: DenyCode,
        reason: &str,
    ) -> Result<T, ServerError> {
        let _ = self.store.record_audit(
            now_ts,
            "connect_deny",
            actor_id,
            key_id,
            src_node_id,
            dst_node_id,
            asset_id,
            None,
            Some(reason),
        );
        Err(ServerError::AccessDenied {
            code,
            reason: reason.to_string(),
        })
    }
}

pub(crate) fn key_covers_asset(
    key: &AccessKeyRecord,
    asset_id: &str,
    asset_groups: &[(GroupRecord, CapabilitySet)],
) -> bool {
    if let Some(allowed_ids) = &key.scope_asset_ids
        && !allowed_ids.iter().any(|id| id == asset_id)
    {
        return false;
    }
    if let Some(scope_gid) = &key.scope_group_id
        && !asset_groups.iter().any(|(g, _)| &g.id == scope_gid)
    {
        return false;
    }
    // Share keys MUST explicitly scope to at least one asset or group.
    if key.kind == AccessKeyKind::Share
        && key.scope_asset_ids.is_none()
        && key.scope_group_id.is_none()
    {
        return false;
    }
    true
}

fn principal_matches(
    principal: &LinkPrincipal,
    node_id: &NodeId,
    group_ids: &HashSet<&str>,
) -> bool {
    match principal {
        LinkPrincipal::Node(n) => n == node_id,
        LinkPrincipal::Group(g) => group_ids.contains(g.as_str()),
    }
}

fn destination_matches(
    dst: &LinkDestination,
    node_id: &NodeId,
    asset_id: Option<&str>,
    group_ids: &HashSet<&str>,
) -> bool {
    match dst {
        LinkDestination::Node(n) => n == node_id,
        LinkDestination::Asset(a) => asset_id.is_some_and(|id| id == a),
        LinkDestination::Group(g) => group_ids.contains(g.as_str()),
    }
}

fn reverse_destination_matches_src(
    dst: &LinkDestination,
    src_node_id: &NodeId,
    src_group_ids: &HashSet<&str>,
) -> bool {
    match dst {
        LinkDestination::Node(n) => n == src_node_id,
        LinkDestination::Group(g) => src_group_ids.contains(g.as_str()),
        LinkDestination::Asset(_) => false,
    }
}

fn resolve_asset_targets(
    asset: &AssetRecord,
    caps: &CapabilitySet,
    requested_targets: &[TargetRule],
) -> Result<Vec<TargetRule>, ServerError> {
    // Non-primary service assets lock strictly to their single configured host:port endpoint.
    if !asset.is_primary_node
        && let Some(port) = asset.target_port
    {
        let locked = TargetRule::new(asset.target_host.clone(), asset.target_proto, port, port)
            .map_err(|e| ServerError::InvalidInput(e.to_string()))?;
        let base = vec![locked];
        return Ok(if requested_targets.is_empty() {
            base
        } else {
            intersect_targets(&base, requested_targets)
        });
    }

    let mut targets = requested_targets.to_vec();
    if targets.is_empty() {
        if caps.contains(Capability::Ssh) {
            targets.push(TargetRule::local_port(PortProtocol::Tcp, 22).unwrap());
        }
        if caps.contains(Capability::Rdp) {
            targets.push(TargetRule::local_port(PortProtocol::Tcp, 3389).unwrap());
        }
    }
    Ok(targets)
}

fn resolve_interconnect_targets(
    dst_asset: Option<&AssetRecord>,
    caps: &CapabilitySet,
    rule_targets: &[TargetRule],
    requested_targets: &[TargetRule],
) -> Result<Vec<TargetRule>, ServerError> {
    // Start with service asset lock if connecting to a specific attached service asset.
    let mut allowed = if let Some(asset) = dst_asset
        && !asset.is_primary_node
        && let Some(port) = asset.target_port
    {
        let locked = TargetRule::new(asset.target_host.clone(), asset.target_proto, port, port)
            .map_err(|e| ServerError::InvalidInput(e.to_string()))?;
        let base = vec![locked];
        if rule_targets.is_empty() {
            base
        } else {
            intersect_targets(&base, rule_targets)
        }
    } else if !rule_targets.is_empty() {
        rule_targets.to_vec()
    } else {
        let mut defaults = Vec::new();
        if caps.contains(Capability::Ssh) {
            defaults.push(TargetRule::local_port(PortProtocol::Tcp, 22).unwrap());
        }
        if caps.contains(Capability::Rdp) {
            defaults.push(TargetRule::local_port(PortProtocol::Tcp, 3389).unwrap());
        }
        defaults
    };

    if !requested_targets.is_empty() {
        if allowed.is_empty()
            && (caps.contains(Capability::Tun) || caps.contains(Capability::PortForward))
        {
            allowed = requested_targets.to_vec();
        } else {
            allowed = intersect_targets(&allowed, requested_targets);
        }
    }
    Ok(allowed)
}
