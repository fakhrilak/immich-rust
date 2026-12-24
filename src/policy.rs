use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::config::Config;
use crate::db::User;

/// Permission action matching Zilog-FS Apache Ranger policy engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Perm {
    Read,
    Write,
    Execute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PolicyUser {
    pub name: String,
    #[serde(default)]
    pub uid: Option<u32>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub s3_access_key: Option<String>,
    #[serde(default)]
    pub s3_secret_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PolicyRule {
    #[serde(default)]
    #[allow(dead_code)]
    pub id: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub name: String,
    pub path: String,
    pub effect: Effect,
    #[serde(default)]
    pub users: Vec<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    pub perms: Vec<Perm>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PolicyStore {
    #[serde(default)]
    pub users: Vec<PolicyUser>,
    #[serde(default)]
    pub policies: Vec<PolicyRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Deny,
    NoPolicy,
}

type CacheKey = (Option<SystemTime>, u64);

fn policy_cache() -> &'static Mutex<HashMap<PathBuf, (CacheKey, PolicyStore)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (CacheKey, PolicyStore)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn load_cached(path: &Path) -> Option<PolicyStore> {
    let stamp = fs::metadata(path)
        .ok()
        .map(|m| (m.modified().ok(), m.len()))?;
    let mut guard = policy_cache().lock().ok()?;
    let needs_reload = guard
        .get(path)
        .map(|(s, _)| *s != stamp)
        .unwrap_or(true);
    if needs_reload {
        let store = fs::read_to_string(path)
            .ok()
            .and_then(|raw| toml::from_str::<PolicyStore>(&raw).ok())
            .unwrap_or_default();
        guard.insert(path.to_path_buf(), (stamp, store));
    }
    guard.get(path).map(|(_, s)| s.clone())
}

fn normalize_path(path: &str) -> String {
    path.trim().trim_matches('/').to_string()
}

fn path_matches_rule(rule_path: &str, vpath: &str) -> bool {
    let rp = normalize_path(rule_path);
    let vp = normalize_path(vpath);
    if rp.is_empty() {
        return true;
    }
    vp == rp || vp.starts_with(&format!("{}/", rp))
}

impl PolicyStore {
    pub fn evaluate(&self, username: &str, vpath: &str, perm: Perm) -> PolicyDecision {
        let mut effective_groups: Vec<String> = Vec::new();
        if let Some(pu) = self.users.iter().find(|u| u.name == username) {
            for g in &pu.groups {
                if !effective_groups.contains(g) {
                    effective_groups.push(g.clone());
                }
            }
        }

        let mut any_covering = false;
        let mut allowed = false;
        for rule in &self.policies {
            if !path_matches_rule(&rule.path, vpath) {
                continue;
            }
            any_covering = true;
            if !rule.perms.contains(&perm) {
                continue;
            }
            let user_match = rule.users.iter().any(|u| u == "*" || u == username);
            let group_match = rule
                .groups
                .iter()
                .any(|g| g == "*" || effective_groups.iter().any(|eg| eg == g));
            if user_match || group_match {
                match rule.effect {
                    Effect::Deny => return PolicyDecision::Deny,
                    Effect::Allow => allowed = true,
                }
            }
        }

        if !any_covering {
            PolicyDecision::NoPolicy
        } else if allowed {
            PolicyDecision::Allow
        } else {
            PolicyDecision::Deny
        }
    }

    pub fn s3_creds_for_user(&self, username: &str) -> Option<(String, String)> {
        let u = self.users.iter().find(|u| u.name == username)?;
        match (&u.s3_access_key, &u.s3_secret_key) {
            (Some(ak), Some(sk)) if !ak.is_empty() && !sk.is_empty() => {
                Some((ak.clone(), sk.clone()))
            }
            _ => None,
        }
    }
}

/// Evaluates Zilog-FS Apache Ranger policy for `(username, vpath, perm)`.
pub fn evaluate_cached(policies_path: &Path, username: &str, vpath: &str, perm: Perm) -> PolicyDecision {
    let Some(store) = load_cached(policies_path) else {
        return PolicyDecision::NoPolicy;
    };
    store.evaluate(username, vpath, perm)
}

/// Returns per-user S3 credentials from `/etc/zilog-fs/policies.toml` if configured,
/// falling back to global `config.s3_access_key` / `config.s3_secret_key`.
pub fn resolve_s3_creds(config: &Config, username: Option<&str>) -> (String, String) {
    if config.enforce_zilog_policies {
        if let Some(name) = username {
            if let Some(store) = load_cached(&config.zilog_policies_path) {
                if let Some(pair) = store.s3_creds_for_user(name) {
                    return pair;
                }
            }
        }
    }
    (config.s3_access_key.clone(), config.s3_secret_key.clone())
}

/// Checks whether `user` is permitted to perform `perm` on a Zilog-FS virtual path.
/// - Returns `true` when `enforce_zilog_policies == false` or policy decision is `Allow`/`NoPolicy`.
/// - Returns `false` when policy decision is `Deny`.
/// - Explicit `deny` rules in `policies.toml` apply even to admin users if named explicitly;
///   otherwise admins pass when no explicit deny matches them.
pub fn check_user_vpath(config: &Config, user: &User, vpath: &str, perm: Perm) -> bool {
    if !config.enforce_zilog_policies {
        return true;
    }
    match evaluate_cached(&config.zilog_policies_path, &user.username, vpath, perm) {
        PolicyDecision::Allow => true,
        PolicyDecision::Deny => false,
        PolicyDecision::NoPolicy => true,
    }
}

/// Checks access for a raw path (either `s3a://`, legacy NFS mount path, or local path).
pub fn check_user_raw_path(config: &Config, user: &User, raw_path: &str, perm: Perm) -> bool {
    if !config.enforce_zilog_policies {
        return true;
    }
    let Some(vpath) = config.zilog_vpath_for(raw_path) else {
        return true;
    };
    check_user_vpath(config, user, &vpath, perm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ranger_deny_overrides_allow_and_default_deny() {
        let toml_str = r#"
[[users]]
name = "alice"
uid = 1001
groups = ["finance"]
s3_access_key = "AK_ALICE"
s3_secret_key = "SK_ALICE"

[[policies]]
id = "p1"
name = "finance-rw"
path = "immich-rs/ftp"
effect = "allow"
groups = ["finance"]
perms = ["read", "execute"]

[[policies]]
id = "p2"
name = "admin-deny"
path = "immich-rs/ftp/admin"
effect = "deny"
users = ["alice"]
perms = ["read", "write", "execute"]
"#;
        let store: PolicyStore = toml::from_str(toml_str).unwrap();
        assert_eq!(
            store.evaluate("alice", "immich-rs/ftp/alice/photo.jpg", Perm::Read),
            PolicyDecision::Allow
        );
        assert_eq!(
            store.evaluate("alice", "immich-rs/ftp/alice/photo.jpg", Perm::Write),
            PolicyDecision::Deny
        );
        assert_eq!(
            store.evaluate("alice", "immich-rs/ftp/admin/secret.jpg", Perm::Read),
            PolicyDecision::Deny
        );
        assert_eq!(
            store.evaluate("bob", "immich-rs/ftp/alice/photo.jpg", Perm::Read),
            PolicyDecision::Deny
        );
        assert_eq!(
            store.evaluate("bob", "other/path.txt", Perm::Read),
            PolicyDecision::NoPolicy
        );
        assert_eq!(
            store.s3_creds_for_user("alice"),
            Some(("AK_ALICE".into(), "SK_ALICE".into()))
        );
    }
}
