use serde::{Deserialize, Serialize};

/// Canonical resource identifiers for Immich-RS Apache Ranger RBAC.
pub const KNOWN_RESOURCES: &[(&str, &str, &str)] = &[
    ("system", "system:config", "Server configuration & bootstrap settings"),
    ("system", "system:storage", "Storage backend config (Local / NFS / S3A) & connection test"),
    ("system", "system:users", "User management (list & register users)"),
    ("system", "system:rbac", "Apache Ranger RBAC groups & policies"),
    ("system", "system:audit", "RBAC audit logs"),
    ("system", "system:scan", "Manual library scan trigger"),
    ("media", "media:assets", "Photos & videos upload, view, favorite, delete"),
    ("media", "media:albums", "Albums create, rename, delete, membership"),
    ("media", "media:iphone", "iPhone USB direct import & auto-sync"),
    ("notes", "notes:blog", "Blog & shared .zilog-notes"),
    ("storage", "storage:webdav", "WebDAV Documents access"),
    ("storage", "storage:ftp", "FTP virtual filesystem access"),
];

pub const KNOWN_PERMS: &[&str] = &["read", "write", "delete", "execute", "admin"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RbacPerm {
    Read,
    Write,
    Delete,
    Execute,
    Admin,
}

impl RbacPerm {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Delete => "delete",
            Self::Execute => "execute",
            Self::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read" | "r" => Some(Self::Read),
            "write" | "w" => Some(Self::Write),
            "delete" | "del" | "d" => Some(Self::Delete),
            "execute" | "exec" | "x" => Some(Self::Execute),
            "admin" | "all" | "*" => Some(Self::Admin),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RbacEffect {
    Allow,
    Deny,
}

impl RbacEffect {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RbacGroup {
    pub id: String,
    pub name: String,
    pub description: String,
    pub member_count: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RbacPolicy {
    pub id: String,
    pub name: String,
    pub description: String,
    pub service: String,
    pub resource: String,
    pub effect: String,
    pub users: Vec<String>,
    pub groups: Vec<String>,
    pub perms: Vec<String>,
    pub is_enabled: bool,
    pub priority: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RbacAuditLog {
    pub id: String,
    pub user_id: Option<String>,
    pub username: String,
    pub service: String,
    pub resource: String,
    pub perm: String,
    pub decision: String,
    pub policy_name: Option<String>,
    pub detail: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RbacEvalResult {
    pub allowed: bool,
    pub decision: String,
    pub matched_policy: Option<String>,
    pub reason: String,
}

fn pattern_matches(pattern: &str, value: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let v = value.trim().to_ascii_lowercase();
    if p.is_empty() || p == "*" {
        return true;
    }
    if p == v {
        return true;
    }
    // Wildcard suffix: "system:*", "media:*", "storage/ftp/*"
    if let Some(prefix) = p.strip_suffix('*') {
        return v.starts_with(prefix);
    }
    // Hierarchical path prefix: "storage/ftp" matches "storage/ftp/alice"
    if v.starts_with(&format!("{}/", p)) || v.starts_with(&format!("{}:", p)) {
        return true;
    }
    false
}

fn perm_matches(rule_perms: &[String], requested: RbacPerm) -> bool {
    let req_str = requested.as_str();
    rule_perms.iter().any(|p| {
        let low = p.trim().to_ascii_lowercase();
        low == req_str || low == "admin" || low == "*" || low == "all"
    })
}

fn subject_matches(
    rule_users: &[String],
    rule_groups: &[String],
    username: &str,
    user_groups: &[String],
) -> bool {
    let uname = username.trim().to_ascii_lowercase();
    let user_hit = rule_users.iter().any(|u| {
        let t = u.trim().to_ascii_lowercase();
        t == "*" || t == uname
    });
    if user_hit {
        return true;
    }
    rule_groups.iter().any(|rg| {
        let rgl = rg.trim().to_ascii_lowercase();
        rgl == "*" || user_groups.iter().any(|ug| ug.trim().to_ascii_lowercase() == rgl)
    })
}

/// Evaluates Apache Ranger RBAC rules for `(username, user_groups, service, resource, perm)`.
///
/// Semantics:
/// 1. Only enabled policies are evaluated.
/// 2. Explicit `deny` ALWAYS overrides any `allow` (even if user is in `admins`).
/// 3. If at least one `allow` matches and no `deny` matches, access is granted.
/// 4. If no `allow` rule matches, default-deny applies.
pub fn evaluate_policies(
    username: &str,
    user_groups: &[String],
    policies: &[RbacPolicy],
    service: &str,
    resource: &str,
    perm: RbacPerm,
) -> RbacEvalResult {
    let mut allowed_by: Option<String> = None;

    for rule in policies {
        if !rule.is_enabled {
            continue;
        }
        if !pattern_matches(&rule.service, service) {
            continue;
        }
        if !pattern_matches(&rule.resource, resource) {
            continue;
        }
        if !perm_matches(&rule.perms, perm) {
            continue;
        }
        if !subject_matches(&rule.users, &rule.groups, username, user_groups) {
            continue;
        }

        match RbacEffect::parse(&rule.effect) {
            Some(RbacEffect::Deny) => {
                return RbacEvalResult {
                    allowed: false,
                    decision: "deny".to_string(),
                    matched_policy: Some(rule.name.clone()),
                    reason: format!("Explicitly denied by policy '{}'", rule.name),
                };
            }
            Some(RbacEffect::Allow) => {
                if allowed_by.is_none() {
                    allowed_by = Some(rule.name.clone());
                }
            }
            None => {}
        }
    }

    if let Some(name) = allowed_by {
        RbacEvalResult {
            allowed: true,
            decision: "allow".to_string(),
            matched_policy: Some(name.clone()),
            reason: format!("Allowed by policy '{}'", name),
        }
    } else {
        RbacEvalResult {
            allowed: false,
            decision: "deny".to_string(),
            matched_policy: None,
            reason: "No matching allow policy (default deny)".to_string(),
        }
    }
}

/// Convenience helper for mapping service + resource when checking defaults.
pub fn default_service_for_resource(resource: &str) -> &str {
    if let Some((svc, _)) = resource.split_once(':') {
        svc
    } else if let Some((svc, _)) = resource.split_once('/') {
        svc
    } else {
        "immich"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_policy(
        name: &str,
        service: &str,
        resource: &str,
        effect: &str,
        users: &[&str],
        groups: &[&str],
        perms: &[&str],
        is_enabled: bool,
    ) -> RbacPolicy {
        RbacPolicy {
            id: name.to_string(),
            name: name.to_string(),
            description: String::new(),
            service: service.to_string(),
            resource: resource.to_string(),
            effect: effect.to_string(),
            users: users.iter().map(|s| s.to_string()).collect(),
            groups: groups.iter().map(|s| s.to_string()).collect(),
            perms: perms.iter().map(|s| s.to_string()).collect(),
            is_enabled,
            priority: 100,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn test_ranger_allow_and_default_deny() {
        let policies = vec![
            mk_policy("admins-all", "*", "*", "allow", &[], &["admins"], &["admin"], true),
            mk_policy("users-media", "media", "media:*", "allow", &[], &["users"], &["read", "write"], true),
        ];

        let admins = vec!["admins".to_string()];
        let users = vec!["users".to_string()];

        let r1 = evaluate_policies("root", &admins, &policies, "system", "system:storage", RbacPerm::Write);
        assert!(r1.allowed);
        assert_eq!(r1.decision, "allow");
        assert_eq!(r1.matched_policy.as_deref(), Some("admins-all"));

        let r2 = evaluate_policies("alice", &users, &policies, "media", "media:assets", RbacPerm::Read);
        assert!(r2.allowed);
        assert_eq!(r2.matched_policy.as_deref(), Some("users-media"));

        // Default deny: regular user cannot write storage config or delete media
        let r3 = evaluate_policies("alice", &users, &policies, "system", "system:storage", RbacPerm::Write);
        assert!(!r3.allowed);
        assert_eq!(r3.matched_policy, None);

        let r4 = evaluate_policies("alice", &users, &policies, "media", "media:assets", RbacPerm::Delete);
        assert!(!r4.allowed);
    }

    #[test]
    fn test_ranger_explicit_deny_overrides_allow() {
        let policies = vec![
            mk_policy("admins-all", "*", "*", "allow", &[], &["admins"], &["admin"], true),
            mk_policy("deny-bob-storage", "system", "system:storage", "deny", &["bob"], &[], &["write"], true),
        ];
        let admins = vec!["admins".to_string()];

        let r_read = evaluate_policies("bob", &admins, &policies, "system", "system:storage", RbacPerm::Read);
        assert!(r_read.allowed);

        let r_write = evaluate_policies("bob", &admins, &policies, "system", "system:storage", RbacPerm::Write);
        assert!(!r_write.allowed);
        assert_eq!(r_write.matched_policy.as_deref(), Some("deny-bob-storage"));
    }

    #[test]
    fn test_disabled_policy_and_hierarchy() {
        let policies = vec![
            mk_policy("disabled-allow", "system", "system:*", "allow", &["alice"], &[], &["read"], false),
            mk_policy("ftp-dir", "storage", "storage/ftp", "allow", &["alice"], &[], &["read", "execute"], true),
        ];
        let none: Vec<String> = vec![];

        let r1 = evaluate_policies("alice", &none, &policies, "system", "system:config", RbacPerm::Read);
        assert!(!r1.allowed);

        let r2 = evaluate_policies("alice", &none, &policies, "storage", "storage/ftp/alice/photo.jpg", RbacPerm::Read);
        assert!(r2.allowed);
        assert_eq!(r2.matched_policy.as_deref(), Some("ftp-dir"));
    }
}
