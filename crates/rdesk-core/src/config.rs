use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::crypto::{IdentityKeys, StoredIdentity};
use crate::protocol::PeerId;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum QualityPreset {
    Auto,
    High,
    Balanced,
    LowBandwidth,
}

impl Default for QualityPreset {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentPeer {
    pub peer_id: PeerId,
    pub alias: String,
    pub fingerprint: Option<String>,
    pub last_connected: Option<DateTime<Utc>>,
    pub favorite: bool,
    #[serde(default)]
    pub mac_address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub relay_url: String,
    pub direct_tcp_port: u16,
    pub allow_incoming: bool,
    pub require_otp_for_attended: bool,
    pub unattended_enabled: bool,
    pub unattended_password_hash: Option<String>,
    pub unattended_trusted_only: bool,
    pub require_consent_for_unattended: bool,
    pub trusted_peers: Vec<PeerId>,
    pub totp_enabled: bool,
    pub totp_secret: Option<String>,
    pub account_token: Option<String>,
    pub account_username: Option<String>,
    pub quality_preset: QualityPreset,
    pub target_fps: u32,
    pub target_bitrate_kbps: u32,
    pub audio_enabled: bool,
    pub device_name: String,
    pub check_updates: bool,
    pub update_manifest_url: String,
    pub webhook_url: Option<String>,
    pub recent_peers: Vec<RecentPeer>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let host = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "rdesk-pc".to_string());
        Self {
            relay_url: "wss://rdesk-relay.riki-api.online/ws".to_string(),
            direct_tcp_port: 7485,
            allow_incoming: true,
            require_otp_for_attended: true,
            unattended_enabled: false,
            unattended_password_hash: None,
            unattended_trusted_only: false,
            require_consent_for_unattended: false,
            trusted_peers: Vec::new(),
            totp_enabled: false,
            totp_secret: None,
            account_token: None,
            account_username: None,
            quality_preset: QualityPreset::Auto,
            target_fps: 30,
            target_bitrate_kbps: 4000,
            audio_enabled: false,
            device_name: host,
            check_updates: true,
            update_manifest_url: "https://rdesk-relay.riki-api.online/update.json".to_string(),
            webhook_url: None,
            recent_peers: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn record_recent(
        &mut self,
        peer_id: PeerId,
        alias: Option<String>,
        fingerprint: Option<String>,
    ) {
        let now = Utc::now();
        if let Some(existing) = self.recent_peers.iter_mut().find(|p| p.peer_id == peer_id) {
            if let Some(a) = alias.filter(|s| !s.trim().is_empty()) {
                existing.alias = a;
            }
            if fingerprint.is_some() {
                existing.fingerprint = fingerprint;
            }
            existing.last_connected = Some(now);
        } else {
            self.recent_peers.insert(
                0,
                RecentPeer {
                    peer_id,
                    alias: alias
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| peer_id.to_string()),
                    fingerprint,
                    last_connected: Some(now),
                    favorite: false,
                    mac_address: None,
                },
            );
        }
        self.recent_peers.sort_by(|a, b| {
            b.favorite
                .cmp(&a.favorite)
                .then_with(|| b.last_connected.cmp(&a.last_connected))
        });
        if self.recent_peers.len() > 50 {
            self.recent_peers.truncate(50);
        }
    }
}

pub fn default_data_dir(service_mode: bool) -> PathBuf {
    if service_mode {
        #[cfg(windows)]
        {
            return PathBuf::from(r"C:\ProgramData\rdesk");
        }
        #[cfg(not(windows))]
        {
            return PathBuf::from("/var/lib/rdesk");
        }
    }
    if let Some(dirs) = ProjectDirs::from("tech", "tardev", "rdesk") {
        return dirs.config_dir().to_path_buf();
    }
    PathBuf::from(".rdesk")
}

pub fn load_or_create_identity(dir: &Path) -> Result<IdentityKeys> {
    fs::create_dir_all(dir)?;
    let path = dir.join("identity.json");
    if path.exists() {
        let raw = fs::read_to_string(&path).context("reading identity.json")?;
        let stored: StoredIdentity = serde_json::from_str(&raw).context("parsing identity.json")?;
        return Ok(IdentityKeys::from_stored(&stored));
    }
    let keys = IdentityKeys::generate();
    let json = serde_json::to_string_pretty(&keys.to_stored())?;
    fs::write(&path, json).context("writing identity.json")?;
    Ok(keys)
}

pub fn load_config(dir: &Path) -> AppConfig {
    let path = dir.join("config.json");
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
            if cfg.update_manifest_url.trim().is_empty()
                || cfg.update_manifest_url == "https://api.github.com/repos/tardev/rdesk/releases/latest"
            {
                cfg.update_manifest_url =
                    "https://rdesk-relay.riki-api.online/update.json".to_string();
                let _ = save_config(dir, &cfg);
            }
            return cfg;
        }
    }
    let cfg = AppConfig::default();
    let _ = save_config(dir, &cfg);
    cfg
}

pub fn save_config(dir: &Path, cfg: &AppConfig) -> Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join("config.json");
    let json = serde_json::to_string_pretty(cfg)?;
    fs::write(path, json)?;
    Ok(())
}
