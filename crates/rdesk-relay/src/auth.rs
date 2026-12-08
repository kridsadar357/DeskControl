use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;
use rdesk_core::crypto::{hash_password, verify_password};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedDevice {
    pub peer_id: String,
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub mac_address: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UserRecord {
    username: String,
    password_hash: String,
    #[serde(default)]
    devices: Vec<SavedDevice>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AccountDb {
    users: HashMap<String, UserRecord>,
}

pub struct AccountStore {
    data_path: Option<PathBuf>,
    db: RwLock<AccountDb>,
    tokens: RwLock<HashMap<String, String>>,
}

impl AccountStore {
    pub fn load_from_env() -> Self {
        let dir = std::env::var("RDESK_DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let data_path = dir.map(|d| {
            let _ = std::fs::create_dir_all(&d);
            d.join("accounts.json")
        });
        let db = data_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str::<AccountDb>(&s).ok())
            .unwrap_or_default();
        Self {
            data_path,
            db: RwLock::new(db),
            tokens: RwLock::new(HashMap::new()),
        }
    }

    fn persist_snapshot(&self, db: &AccountDb) {
        if let Some(path) = &self.data_path {
            if let Ok(json) = serde_json::to_string_pretty(db) {
                let tmp = path.with_extension("json.tmp");
                if std::fs::write(&tmp, json).is_ok() {
                    let _ = std::fs::rename(tmp, path);
                }
            }
        }
    }

    fn issue_token() -> String {
        let mut raw = [0u8; 24];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let mut s = String::with_capacity(48);
        for b in raw {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    pub async fn register(&self, username: &str, password: &str) -> Result<(String, String), String> {
        let uname = username.trim().to_ascii_lowercase();
        if uname.len() < 3 || uname.len() > 32 || !uname.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.') {
            return Err("username must be 3-32 chars (letters, digits, _ - .)".into());
        }
        if password.chars().count() < 6 {
            return Err("password must be at least 6 characters".into());
        }
        let hash = hash_password(password).map_err(|e| format!("hash error: {e}"))?;
        let mut db = self.db.write().await;
        if db.users.contains_key(&uname) {
            return Err("username already exists".into());
        }
        db.users.insert(
            uname.clone(),
            UserRecord {
                username: uname.clone(),
                password_hash: hash,
                devices: Vec::new(),
            },
        );
        self.persist_snapshot(&db);
        drop(db);

        let token = Self::issue_token();
        self.tokens.write().await.insert(token.clone(), uname.clone());
        Ok((token, uname))
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<(String, String, Vec<SavedDevice>), String> {
        let uname = username.trim().to_ascii_lowercase();
        let db = self.db.read().await;
        let user = db
            .users
            .get(&uname)
            .ok_or_else(|| "invalid username or password".to_string())?;
        if !verify_password(password, &user.password_hash) {
            return Err("invalid username or password".into());
        }
        let devices = user.devices.clone();
        drop(db);

        let token = Self::issue_token();
        self.tokens.write().await.insert(token.clone(), uname.clone());
        Ok((token, uname, devices))
    }

    pub async fn list_devices(&self, token: &str) -> Result<(String, Vec<SavedDevice>), String> {
        let uname = self
            .tokens
            .read()
            .await
            .get(token)
            .cloned()
            .ok_or_else(|| "invalid or expired session token".to_string())?;
        let db = self.db.read().await;
        let devices = db
            .users
            .get(&uname)
            .map(|u| u.devices.clone())
            .unwrap_or_default();
        Ok((uname, devices))
    }

    pub async fn upsert_device(
        &self,
        token: &str,
        mut dev: SavedDevice,
    ) -> Result<Vec<SavedDevice>, String> {
        let uname = self
            .tokens
            .read()
            .await
            .get(token)
            .cloned()
            .ok_or_else(|| "invalid or expired session token".to_string())?;
        let compact: String = dev.peer_id.chars().filter(|c| c.is_ascii_digit()).collect();
        if compact.len() != 9 {
            return Err("peer_id must be 9 digits".into());
        }
        dev.peer_id = compact;
        dev.updated_at = Self::now_secs();

        let mut db = self.db.write().await;
        let user = db
            .users
            .get_mut(&uname)
            .ok_or_else(|| "account not found".to_string())?;
        if let Some(existing) = user.devices.iter_mut().find(|d| d.peer_id == dev.peer_id) {
            if !dev.alias.trim().is_empty() {
                existing.alias = dev.alias.trim().to_string();
            }
            if !dev.mac_address.trim().is_empty() {
                existing.mac_address = dev.mac_address.trim().to_string();
            }
            if !dev.fingerprint.trim().is_empty() {
                existing.fingerprint = dev.fingerprint.trim().to_string();
            }
            existing.updated_at = dev.updated_at;
        } else {
            user.devices.push(dev);
        }
        let res = user.devices.clone();
        self.persist_snapshot(&db);
        Ok(res)
    }

    pub async fn delete_device(&self, token: &str, peer_id: &str) -> Result<Vec<SavedDevice>, String> {
        let uname = self
            .tokens
            .read()
            .await
            .get(token)
            .cloned()
            .ok_or_else(|| "invalid or expired session token".to_string())?;
        let compact: String = peer_id.chars().filter(|c| c.is_ascii_digit()).collect();
        let mut db = self.db.write().await;
        let user = db
            .users
            .get_mut(&uname)
            .ok_or_else(|| "account not found".to_string())?;
        user.devices.retain(|d| d.peer_id != compact);
        let res = user.devices.clone();
        self.persist_snapshot(&db);
        Ok(res)
    }
}
