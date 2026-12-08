use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use argon2::password_hash::rand_core::OsRng as ArgonOsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use snow::{Builder, HandshakeState, TransportState};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};

use crate::protocol::{decode_versioned, encode_versioned, PeerId, MAX_FRAME_SIZE};

const NOISE_PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const MAX_NOISE_PACKET: usize = 65535;
const MAX_CHUNK_PAYLOAD: usize = 60_000;
const CHUNK_FIRST: u8 = 0x01;
const CHUNK_LAST: u8 = 0x02;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("noise protocol error: {0}")]
    Noise(#[from] snow::Error),
    #[error("signature verification failed")]
    BadSignature,
    #[error("peer id mismatch: expected {expected}, got {got}")]
    PeerIdMismatch { expected: PeerId, got: PeerId },
    #[error("missing remote static key after noise handshake")]
    MissingRemoteStatic,
    #[error("protocol serialization error: {0}")]
    Protocol(#[from] crate::protocol::ProtocolError),
    #[error("encrypted frame too large ({0} bytes)")]
    FrameTooLarge(usize),
    #[error("invalid encrypted chunk sequence")]
    InvalidChunkSequence,
    #[error("password hashing failed: {0}")]
    PasswordHash(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredIdentity {
    pub ed25519_secret: [u8; 32],
    pub x25519_secret: [u8; 32],
    pub id_salt: u32,
}

#[derive(Clone)]
pub struct IdentityKeys {
    pub ed25519_signing: SigningKey,
    pub ed25519_public: [u8; 32],
    pub x25519_secret: [u8; 32],
    pub x25519_public: [u8; 32],
    pub id_salt: u32,
    pub peer_id: PeerId,
}

impl std::fmt::Debug for IdentityKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityKeys")
            .field("peer_id", &self.peer_id)
            .field("fingerprint", &self.fingerprint())
            .finish()
    }
}

impl IdentityKeys {
    pub fn generate() -> Self {
        let mut rng = rand::thread_rng();
        let mut ed_bytes = [0u8; 32];
        rng.fill(&mut ed_bytes);
        let id_salt: u32 = rng.gen();
        let x_secret = X25519StaticSecret::random_from_rng(rng);
        Self::from_secrets(ed_bytes, x_secret.to_bytes(), id_salt)
    }

    pub fn from_secrets(ed25519_secret: [u8; 32], x25519_secret: [u8; 32], id_salt: u32) -> Self {
        let ed25519_signing = SigningKey::from_bytes(&ed25519_secret);
        let ed25519_public = ed25519_signing.verifying_key().to_bytes();
        let x_static = X25519StaticSecret::from(x25519_secret);
        let x25519_public = X25519PublicKey::from(&x_static).to_bytes();
        let peer_id = derive_peer_id(&ed25519_public, id_salt);
        Self {
            ed25519_signing,
            ed25519_public,
            x25519_secret,
            x25519_public,
            id_salt,
            peer_id,
        }
    }

    pub fn to_stored(&self) -> StoredIdentity {
        StoredIdentity {
            ed25519_secret: self.ed25519_signing.to_bytes(),
            x25519_secret: self.x25519_secret,
            id_salt: self.id_salt,
        }
    }

    pub fn from_stored(stored: &StoredIdentity) -> Self {
        Self::from_secrets(stored.ed25519_secret, stored.x25519_secret, stored.id_salt)
    }

    pub fn fingerprint(&self) -> String {
        peer_fingerprint(&self.ed25519_public)
    }

    pub fn sign_registration(&self, nonce: &[u8; 32]) -> Vec<u8> {
        let msg = registration_signing_bytes(nonce, self.peer_id, &self.x25519_public);
        self.ed25519_signing.sign(&msg).to_bytes().to_vec()
    }

    pub fn build_identity_proof(&self) -> IdentityProof {
        let msg = identity_binding_bytes(&self.x25519_public, self.peer_id, self.id_salt);
        let signature = self.ed25519_signing.sign(&msg).to_bytes().to_vec();
        IdentityProof {
            peer_id: self.peer_id,
            id_salt: self.id_salt,
            ed25519_pk: self.ed25519_public,
            signature,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityProof {
    pub peer_id: PeerId,
    pub id_salt: u32,
    pub ed25519_pk: [u8; 32],
    pub signature: Vec<u8>,
}

pub fn derive_peer_id(ed25519_pk: &[u8; 32], salt: u32) -> PeerId {
    let mut hasher = Sha256::new();
    hasher.update(b"rdesk-peer-id-v1");
    hasher.update(ed25519_pk);
    hasher.update(salt.to_le_bytes());
    let digest = hasher.finalize();
    let val = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
    PeerId(PeerId::MIN + (val % 900_000_000))
}

pub fn peer_fingerprint(ed25519_pk: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"rdesk-fp-v1");
    hasher.update(ed25519_pk);
    let digest = hasher.finalize();
    format!(
        "{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
    )
}

pub fn session_sas_code(handshake_hash: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"rdesk-sas-v1");
    hasher.update(handshake_hash);
    let digest = hasher.finalize();
    let num = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{:03}-{:03}", num / 1000, num % 1000)
}

fn registration_signing_bytes(
    nonce: &[u8; 32],
    peer_id: PeerId,
    x25519_pk: &[u8; 32],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(17 + 32 + 4 + 32);
    out.extend_from_slice(b"rdesk-register-v1");
    out.extend_from_slice(nonce);
    out.extend_from_slice(&peer_id.0.to_le_bytes());
    out.extend_from_slice(x25519_pk);
    out
}

fn identity_binding_bytes(x25519_pk: &[u8; 32], peer_id: PeerId, id_salt: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(17 + 32 + 4 + 4);
    out.extend_from_slice(b"rdesk-identity-v1");
    out.extend_from_slice(x25519_pk);
    out.extend_from_slice(&peer_id.0.to_le_bytes());
    out.extend_from_slice(&id_salt.to_le_bytes());
    out
}

pub fn verify_registration(
    peer_id: PeerId,
    id_salt: u32,
    ed25519_pk: &[u8; 32],
    x25519_pk: &[u8; 32],
    nonce: &[u8; 32],
    signature: &[u8],
) -> Result<(), CryptoError> {
    let derived = derive_peer_id(ed25519_pk, id_salt);
    if derived != peer_id {
        return Err(CryptoError::PeerIdMismatch {
            expected: derived,
            got: peer_id,
        });
    }
    let vk = VerifyingKey::from_bytes(ed25519_pk).map_err(|_| CryptoError::BadSignature)?;
    let sig = Signature::from_slice(signature).map_err(|_| CryptoError::BadSignature)?;
    let msg = registration_signing_bytes(nonce, peer_id, x25519_pk);
    vk.verify(&msg, &sig).map_err(|_| CryptoError::BadSignature)
}

pub fn verify_identity_proof(
    proof: &IdentityProof,
    remote_x25519_pk: &[u8],
    expected_peer_id: Option<PeerId>,
) -> Result<(), CryptoError> {
    let x_pk: [u8; 32] = remote_x25519_pk
        .try_into()
        .map_err(|_| CryptoError::MissingRemoteStatic)?;
    let derived = derive_peer_id(&proof.ed25519_pk, proof.id_salt);
    if derived != proof.peer_id {
        return Err(CryptoError::PeerIdMismatch {
            expected: derived,
            got: proof.peer_id,
        });
    }
    if let Some(expected) = expected_peer_id {
        if proof.peer_id != expected {
            return Err(CryptoError::PeerIdMismatch {
                expected,
                got: proof.peer_id,
            });
        }
    }
    let vk = VerifyingKey::from_bytes(&proof.ed25519_pk).map_err(|_| CryptoError::BadSignature)?;
    let sig = Signature::from_slice(&proof.signature).map_err(|_| CryptoError::BadSignature)?;
    let msg = identity_binding_bytes(&x_pk, proof.peer_id, proof.id_salt);
    vk.verify(&msg, &sig).map_err(|_| CryptoError::BadSignature)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseRole {
    Initiator,
    Responder,
}

#[derive(Debug, Clone)]
pub struct VerifiedPeerInfo {
    pub peer_id: PeerId,
    pub ed25519_pk: [u8; 32],
    pub fingerprint: String,
    pub session_sas: String,
}

pub struct NoiseHandshake {
    state: HandshakeState,
    role: NoiseRole,
    identity: IdentityKeys,
    expected_peer_id: Option<PeerId>,
    remote_peer: Option<VerifiedPeerInfo>,
}

impl NoiseHandshake {
    pub fn new(
        role: NoiseRole,
        identity: IdentityKeys,
        expected_peer_id: Option<PeerId>,
    ) -> Result<Self, CryptoError> {
        let builder = Builder::new(NOISE_PATTERN.parse()?).local_private_key(&identity.x25519_secret);
        let state = match role {
            NoiseRole::Initiator => builder.build_initiator()?,
            NoiseRole::Responder => builder.build_responder()?,
        };
        Ok(Self {
            state,
            role,
            identity,
            expected_peer_id,
            remote_peer: None,
        })
    }

    pub fn role(&self) -> NoiseRole {
        self.role
    }

    pub fn is_finished(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// Initiator starts handshake by creating message 1 (`-> e`).
    pub fn initiator_write_msg1(&mut self) -> Result<Vec<u8>, CryptoError> {
        let mut out = vec![0u8; MAX_NOISE_PACKET];
        let len = self.state.write_message(&[], &mut out)?;
        out.truncate(len);
        Ok(out)
    }

    /// Responder reads message 1 and writes message 2 (`<- e, ee, s, es`) containing encrypted identity proof.
    pub fn responder_process_msg1_and_write_msg2(
        &mut self,
        msg1: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let mut payload = vec![0u8; MAX_NOISE_PACKET];
        let _ = self.state.read_message(msg1, &mut payload)?;
        let proof_bytes = encode_versioned(&self.identity.build_identity_proof())?;
        let mut out = vec![0u8; MAX_NOISE_PACKET];
        let len = self.state.write_message(&proof_bytes, &mut out)?;
        out.truncate(len);
        Ok(out)
    }

    /// Initiator reads message 2, verifies host proof, and writes message 3 (`-> s, se`) with viewer proof.
    pub fn initiator_process_msg2_and_write_msg3(
        &mut self,
        msg2: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let mut payload = vec![0u8; MAX_NOISE_PACKET];
        let plen = self.state.read_message(msg2, &mut payload)?;
        let proof: IdentityProof = decode_versioned(&payload[..plen])?;
        let remote_static = self
            .state
            .get_remote_static()
            .ok_or(CryptoError::MissingRemoteStatic)?;
        verify_identity_proof(&proof, remote_static, self.expected_peer_id)?;

        let my_proof_bytes = encode_versioned(&self.identity.build_identity_proof())?;
        let mut out = vec![0u8; MAX_NOISE_PACKET];
        let len = self.state.write_message(&my_proof_bytes, &mut out)?;
        out.truncate(len);

        let sas = session_sas_code(self.state.get_handshake_hash());
        self.remote_peer = Some(VerifiedPeerInfo {
            peer_id: proof.peer_id,
            ed25519_pk: proof.ed25519_pk,
            fingerprint: peer_fingerprint(&proof.ed25519_pk),
            session_sas: sas,
        });
        Ok(out)
    }

    /// Responder reads message 3 and verifies viewer proof.
    pub fn responder_process_msg3(&mut self, msg3: &[u8]) -> Result<(), CryptoError> {
        let mut payload = vec![0u8; MAX_NOISE_PACKET];
        let plen = self.state.read_message(msg3, &mut payload)?;
        let proof: IdentityProof = decode_versioned(&payload[..plen])?;
        let remote_static = self
            .state
            .get_remote_static()
            .ok_or(CryptoError::MissingRemoteStatic)?;
        verify_identity_proof(&proof, remote_static, self.expected_peer_id)?;
        let sas = session_sas_code(self.state.get_handshake_hash());
        self.remote_peer = Some(VerifiedPeerInfo {
            peer_id: proof.peer_id,
            ed25519_pk: proof.ed25519_pk,
            fingerprint: peer_fingerprint(&proof.ed25519_pk),
            session_sas: sas,
        });
        Ok(())
    }

    pub fn into_channel(self) -> Result<(NoiseChannel, VerifiedPeerInfo), CryptoError> {
        let peer = self.remote_peer.ok_or(CryptoError::MissingRemoteStatic)?;
        let transport = self.state.into_transport_mode()?;
        Ok((NoiseChannel::new(transport), peer))
    }
}

#[derive(Clone)]
pub struct NoiseEncryptor {
    transport: Arc<Mutex<TransportState>>,
}

pub struct NoiseDecryptor {
    transport: Arc<Mutex<TransportState>>,
    reassembly: Vec<u8>,
    in_message: bool,
}

#[derive(Clone)]
pub struct NoiseChannel {
    transport: Arc<Mutex<TransportState>>,
}

impl NoiseChannel {
    fn new(transport: TransportState) -> Self {
        Self {
            transport: Arc::new(Mutex::new(transport)),
        }
    }

    pub fn split(&self) -> (NoiseEncryptor, NoiseDecryptor) {
        (
            NoiseEncryptor {
                transport: Arc::clone(&self.transport),
            },
            NoiseDecryptor {
                transport: Arc::clone(&self.transport),
                reassembly: Vec::new(),
                in_message: false,
            },
        )
    }
}

impl NoiseEncryptor {
    /// Encrypts an arbitrary-sized plaintext payload into ordered Noise AEAD packets.
    pub fn encrypt_frame(&self, plaintext: &[u8]) -> Result<Vec<Vec<u8>>, CryptoError> {
        if plaintext.len() > MAX_FRAME_SIZE {
            return Err(CryptoError::FrameTooLarge(plaintext.len()));
        }
        let mut packets = Vec::new();
        let mut guard = self.transport.lock().expect("noise transport mutex poisoned");
        if plaintext.is_empty() {
            let mut out = vec![0u8; MAX_NOISE_PACKET];
            let chunk = [CHUNK_FIRST | CHUNK_LAST];
            let len = guard.write_message(&chunk, &mut out)?;
            out.truncate(len);
            packets.push(out);
            return Ok(packets);
        }

        let total_chunks = plaintext.len().div_ceil(MAX_CHUNK_PAYLOAD);
        for (idx, slice) in plaintext.chunks(MAX_CHUNK_PAYLOAD).enumerate() {
            let mut flags = 0u8;
            if idx == 0 {
                flags |= CHUNK_FIRST;
            }
            if idx + 1 == total_chunks {
                flags |= CHUNK_LAST;
            }
            let mut plain_chunk = Vec::with_capacity(1 + slice.len());
            plain_chunk.push(flags);
            plain_chunk.extend_from_slice(slice);
            let mut out = vec![0u8; slice.len() + 64];
            let len = guard.write_message(&plain_chunk, &mut out)?;
            out.truncate(len);
            packets.push(out);
        }
        Ok(packets)
    }

    pub fn encrypt_message<T: Serialize>(&self, msg: &T) -> Result<Vec<Vec<u8>>, CryptoError> {
        let encoded = encode_versioned(msg)?;
        self.encrypt_frame(&encoded)
    }
}

impl NoiseDecryptor {
    /// Decrypts a single Noise packet and returns `Some(complete_frame)` when a message finishes.
    pub fn decrypt_packet(&mut self, packet: &[u8]) -> Result<Option<Vec<u8>>, CryptoError> {
        let mut plain = vec![0u8; packet.len() + 64];
        let len = {
            let mut guard = self.transport.lock().expect("noise transport mutex poisoned");
            guard.read_message(packet, &mut plain)?
        };
        if len < 1 {
            return Err(CryptoError::InvalidChunkSequence);
        }
        let flags = plain[0];
        let body = &plain[1..len];
        let is_first = (flags & CHUNK_FIRST) != 0;
        let is_last = (flags & CHUNK_LAST) != 0;

        if is_first {
            if self.in_message {
                return Err(CryptoError::InvalidChunkSequence);
            }
            self.reassembly.clear();
            self.in_message = true;
        } else if !self.in_message {
            return Err(CryptoError::InvalidChunkSequence);
        }

        if self.reassembly.len() + body.len() > MAX_FRAME_SIZE {
            self.reassembly.clear();
            self.in_message = false;
            return Err(CryptoError::FrameTooLarge(self.reassembly.len() + body.len()));
        }

        self.reassembly.extend_from_slice(body);
        if is_last {
            self.in_message = false;
            Ok(Some(std::mem::take(&mut self.reassembly)))
        } else {
            Ok(None)
        }
    }
}

/// Generates an unambiguous 8-character one-time password.
pub fn generate_otp() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| {
            let idx = rng.gen_range(0..ALPHABET.len());
            ALPHABET[idx] as char
        })
        .collect()
}

pub fn verify_otp(provided: &str, expected: &str) -> bool {
    let a = provided.trim().to_ascii_uppercase();
    let b = expected.trim().to_ascii_uppercase();
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn hash_password(password: &str) -> Result<String, CryptoError> {
    let salt = SaltString::generate(&mut ArgonOsRng);
    let argon2 = Argon2::default();
    argon2
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| CryptoError::PasswordHash(e.to_string()))
}

pub fn verify_password(password: &str, phc_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

#[derive(Debug, Default)]
pub struct AuthRateLimiter {
    entries: HashMap<String, RateEntry>,
}

#[derive(Debug)]
struct RateEntry {
    failures: u32,
    locked_until: Option<Instant>,
    last_failure: Instant,
}

impl AuthRateLimiter {
    pub fn check_allowed(&mut self, key: &str) -> Result<(), u32> {
        let now = Instant::now();
        if let Some(entry) = self.entries.get_mut(key) {
            if now.duration_since(entry.last_failure) > Duration::from_secs(600) {
                self.entries.remove(key);
                return Ok(());
            }
            if let Some(until) = entry.locked_until {
                if now < until {
                    let rem = (until - now).as_secs().max(1) as u32;
                    return Err(rem);
                }
            }
        }
        Ok(())
    }

    pub fn record_failure(&mut self, key: &str) -> Option<u32> {
        let now = Instant::now();
        let entry = self.entries.entry(key.to_string()).or_insert(RateEntry {
            failures: 0,
            locked_until: None,
            last_failure: now,
        });
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failure = now;
        if entry.failures >= 5 {
            let exp = (entry.failures - 5).min(4);
            let secs = (30u64 << exp).min(300) as u32;
            entry.locked_until = Some(now + Duration::from_secs(secs as u64));
            Some(secs)
        } else {
            None
        }
    }

    pub fn record_success(&mut self, key: &str) {
        self.entries.remove(key);
    }
}

// ---------------- RFC 6238 TOTP (HMAC-SHA1 + Base32) ----------------

const B32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn generate_totp_secret() -> String {
    let mut raw = [0u8; 20];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut raw);
    base32_encode(&raw)
}

pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::new();
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for &b in data {
        buf = (buf << 8) | (b as u32);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(B32_ALPHABET[((buf >> bits) & 0x1F) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(B32_ALPHABET[((buf << (5 - bits)) & 0x1F) as usize] as char);
    }
    out
}

pub fn base32_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for ch in input.bytes() {
        if ch == b'=' || ch == b' ' || ch == b'-' {
            continue;
        }
        let upper = ch.to_ascii_uppercase();
        let val = B32_ALPHABET.iter().position(|&c| c == upper)? as u32;
        buf = (buf << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, &word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let h = sha1_digest(key);
        k_block[..20].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(msg);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    outer.extend_from_slice(&opad);
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

pub fn totp_code(secret_b32: &str, unix_secs: u64) -> Option<String> {
    let key = base32_decode(secret_b32)?;
    let counter = unix_secs / 30;
    let hash = hmac_sha1(&key, &counter.to_be_bytes());
    let offset = (hash[19] & 0x0F) as usize;
    let bin = ((hash[offset] as u32 & 0x7F) << 24)
        | ((hash[offset + 1] as u32) << 16)
        | ((hash[offset + 2] as u32) << 8)
        | (hash[offset + 3] as u32);
    Some(format!("{:06}", bin % 1_000_000))
}

pub fn verify_totp_at(secret_b32: &str, code: &str, unix_secs: u64) -> bool {
    let clean: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if clean.len() != 6 {
        return false;
    }
    for delta in [-30i64, 0, 30] {
        let t = (unix_secs as i64 + delta).max(0) as u64;
        if totp_code(secret_b32, t).as_deref() == Some(clean.as_str()) {
            return true;
        }
    }
    false
}

pub fn verify_totp(secret_b32: &str, code: &str) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    verify_totp_at(secret_b32, code, now)
}

pub fn totp_otpauth_uri(account_label: &str, secret_b32: &str) -> String {
    format!(
        "otpauth://totp/DeskControl:{}?secret={}&issuer=DeskControl&digits=6&period=30",
        url::form_urlencoded::byte_serialize(account_label.as_bytes()).collect::<String>(),
        secret_b32
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SessionMessage;

    #[test]
    fn identity_registration_and_tamper_detection() {
        let id = IdentityKeys::generate();
        let nonce = [7u8; 32];
        let sig = id.sign_registration(&nonce);
        verify_registration(
            id.peer_id,
            id.id_salt,
            &id.ed25519_public,
            &id.x25519_public,
            &nonce,
            &sig,
        )
        .unwrap();

        // Wrong peer id must fail
        let fake_id = PeerId(if id.peer_id.0 == 123_456_789 {
            123_456_790
        } else {
            123_456_789
        });
        assert!(verify_registration(
            fake_id,
            id.id_salt,
            &id.ed25519_public,
            &id.x25519_public,
            &nonce,
            &sig
        )
        .is_err());

        // Wrong nonce must fail
        let bad_nonce = [8u8; 32];
        assert!(verify_registration(
            id.peer_id,
            id.id_salt,
            &id.ed25519_public,
            &id.x25519_public,
            &bad_nonce,
            &sig
        )
        .is_err());
    }

    #[test]
    fn noise_xx_handshake_and_large_chunked_encryption() {
        let host = IdentityKeys::generate();
        let viewer = IdentityKeys::generate();

        let mut v_hs = NoiseHandshake::new(NoiseRole::Initiator, viewer.clone(), Some(host.peer_id)).unwrap();
        let mut h_hs = NoiseHandshake::new(NoiseRole::Responder, host.clone(), None).unwrap();

        let m1 = v_hs.initiator_write_msg1().unwrap();
        let m2 = h_hs.responder_process_msg1_and_write_msg2(&m1).unwrap();
        let m3 = v_hs.initiator_process_msg2_and_write_msg3(&m2).unwrap();
        h_hs.responder_process_msg3(&m3).unwrap();

        let (v_chan, v_remote) = v_hs.into_channel().unwrap();
        let (h_chan, h_remote) = h_hs.into_channel().unwrap();

        assert_eq!(v_remote.peer_id, host.peer_id);
        assert_eq!(h_remote.peer_id, viewer.peer_id);
        assert_eq!(v_remote.session_sas, h_remote.session_sas);
        assert_eq!(v_remote.fingerprint, host.fingerprint());
        assert_eq!(h_remote.fingerprint, viewer.fingerprint());

        let (v_enc, mut v_dec) = v_chan.split();
        let (h_enc, mut h_dec) = h_chan.split();

        // Multi-chunk encrypted message (> 60KB)
        let big_payload = vec![0xABu8; 200_000];
        let msg = SessionMessage::Clipboard(crate::protocol::ClipboardPayload::ImagePng {
            seq: 1,
            width: 800,
            height: 600,
            png_bytes: big_payload.clone(),
        });
        let packets = v_enc.encrypt_message(&msg).unwrap();
        assert!(packets.len() >= 4);

        let mut assembled = None;
        for pkt in &packets {
            assembled = h_dec.decrypt_packet(pkt).unwrap();
        }
        let decoded: SessionMessage = decode_versioned(&assembled.unwrap()).unwrap();
        assert_eq!(decoded, msg);

        // Reverse direction small message
        let ack = SessionMessage::Pong { ts_ms: 999 };
        let pkts2 = h_enc.encrypt_message(&ack).unwrap();
        assert_eq!(pkts2.len(), 1);
        let plain2 = v_dec.decrypt_packet(&pkts2[0]).unwrap().unwrap();
        assert_eq!(decode_versioned::<SessionMessage>(&plain2).unwrap(), ack);
    }

    #[test]
    fn argon2_password_and_rate_limiter() {
        let hash = hash_password("Secret#123").unwrap();
        assert!(verify_password("Secret#123", &hash));
        assert!(!verify_password("wrong", &hash));

        let mut rl = AuthRateLimiter::default();
        for _ in 0..4 {
            assert!(rl.check_allowed("peer1").is_ok());
            assert!(rl.record_failure("peer1").is_none());
        }
        assert!(rl.record_failure("peer1").is_some());
        assert!(rl.check_allowed("peer1").is_err());
        rl.record_success("peer1");
        assert!(rl.check_allowed("peer1").is_ok());
    }

    #[test]
    fn totp_rfc6238_and_roundtrip() {
        // RFC 6238 SHA-1 test vector: secret "12345678901234567890" at t=59 => 94287082 (mod 10^6 = 287082)
        let b32 = base32_encode(b"12345678901234567890");
        assert_eq!(b32, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(totp_code(&b32, 59).as_deref(), Some("287082"));
        assert!(verify_totp_at(&b32, "287082", 59));
        assert!(verify_totp_at(&b32, "287082", 89)); // +1 step tolerance
        assert!(!verify_totp_at(&b32, "000000", 59));

        let sec = generate_totp_secret();
        let code = totp_code(&sec, 1_700_000_000).unwrap();
        assert!(verify_totp_at(&sec, &code, 1_700_000_000));
    }
}
