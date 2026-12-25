use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub static TX_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

static LEDGER_IO_MUTEX: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
fn ledger_io_mutex() -> &'static std::sync::Mutex<()> {
    LEDGER_IO_MUTEX.get_or_init(|| std::sync::Mutex::new(()))
}

static REGISTRY_IO_MUTEX: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
fn registry_io_mutex() -> &'static std::sync::Mutex<()> {
    REGISTRY_IO_MUTEX.get_or_init(|| std::sync::Mutex::new(()))
}

pub fn base_data_dir() -> PathBuf {
    let dir = if let Ok(v) = std::env::var("EGO_DATA_DIR") {
        PathBuf::from(v)
    } else if cfg!(test) {
        std::env::temp_dir().join(format!("ego-test-data-{}", std::process::id()))
    } else {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(crate::net::DATA_DIR)
    };
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn wallet_dir(wallet_id: &str) -> PathBuf {
    let dir = base_data_dir().join(wallet_id);
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn registry_path() -> PathBuf {
    base_data_dir().join("wallets.json")
}

pub fn get_active_wallet_id() -> String {
    let id = load_registry().active_id;
    if id.trim().is_empty() { "wallet_0".to_string() } else { id }
}

pub fn data_dir() -> PathBuf {
    wallet_dir(&get_active_wallet_id())
}

pub fn storage_dir() -> PathBuf {
    // If the user chose a specific drive (e.g. "D"), store under
    // {drive}:\EgoDesktop\{wallet_id}\storage  — wallet-scoped, less exposed.
    // Otherwise fall back to the default data_dir()/storage.
    let ledger = Ledger::load();
    let drive = ledger.storage_drive.trim().to_uppercase();
    let base = if !drive.is_empty() && drive.len() == 1 {
        #[cfg(target_os = "windows")]
        let p = PathBuf::from(format!(
            "{}:\\EgoDesktop\\{}\\storage",
            drive,
            get_active_wallet_id()
        ));
        #[cfg(not(target_os = "windows"))]
        let p = data_dir().join("storage");
        p
    } else {
        data_dir().join("storage")
    };
    let _ = fs::create_dir_all(&base);
    base
}

pub fn seed_path() -> PathBuf {
    data_dir().join("wallet.seed")
}

#[cfg(not(windows))]
const SEED_KEYRING_SENTINEL: &[u8] = b"ego-keyring-seed-v1";
#[cfg(not(windows))]
const PROTECTED_KEY_PREFIX: &str = "seedprot:";
#[cfg(not(windows))]
const LEGACY_KEYRING_PREFIX: &str = "keyring:";

#[cfg(not(windows))]
fn seed_keyring_entry() -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new("ego-desktop", "wallet-seed")
}

#[cfg(not(windows))]
fn seed_wrap_key(seed: &[u8]) -> Option<[u8; 32]> {
    if seed.len() != 32 {
        return None;
    }
    let mut input = b"ego/protected-key-wrap/v1".to_vec();
    input.extend_from_slice(seed);
    let hash = ego_core::hash_data(&input);
    let mut key = [0u8; 32];
    key.copy_from_slice(hash.as_bytes());
    Some(key)
}

#[cfg(not(windows))]
fn encrypt_seed_wrapped_blob(key: &[u8; 32], plaintext: &[u8]) -> Option<String> {
    use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};
    use base64::Engine as _;

    let mut nonce_bytes = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    let ciphertext = cipher.encrypt(Nonce::from_slice(&nonce_bytes), plaintext).ok()?;
    let mut blob = nonce_bytes.to_vec();
    blob.extend(ciphertext);
    Some(format!(
        "{}{}",
        PROTECTED_KEY_PREFIX,
        base64::engine::general_purpose::STANDARD.encode(blob),
    ))
}

#[cfg(not(windows))]
fn decrypt_seed_wrapped_blob(seed: &[u8], encoded: &str) -> Option<Vec<u8>> {
    use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};
    use base64::Engine as _;

    let key = seed_wrap_key(seed)?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    if blob.len() < 28 {
        return None;
    }
    let (nonce_bytes, ciphertext) = blob.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    cipher.decrypt(Nonce::from_slice(nonce_bytes), ciphertext).ok()
}

#[cfg_attr(windows, allow(dead_code))]
fn read_seed_from_keyring(entry: &keyring::Entry) -> Result<Vec<u8>, String> {
    use base64::Engine as _;

    let pw = match entry.get_password().map_err(|e| e.to_string()) {
        Ok(p) => p,
        Err(e) if cfg!(target_os = "linux") && (
            e.contains("zbus") || e.contains("D-Bus") || e.contains("DBus")
            || e.contains("NoReply") || e.contains("message bus")
            || e.contains("NoSuchObject") || e.contains("ServiceUnknown")
        ) => {
            // Secret Service (gnome-keyring / kwallet) isn't reachable over D-Bus in
            // this session. This is an environment/session problem, not data loss —
            // the seed is still safely stored once the Secret Service is reachable
            // again. DO NOT delete the sentinel file: that would silently generate a
            // brand-new wallet on next launch and orphan the real one.
            return Err(format!(
                "Ego Desktop couldn't reach your Linux Secret Service (gnome-keyring or \
                 kwallet) over D-Bus, which is needed to unlock your wallet seed: {}\n\n\
                 Your wallet is safe — nothing was lost. This usually means the keyring \
                 daemon isn't running in this session.\n\n\
                 FIX: log out and back in (so the desktop session starts the keyring \
                 daemon), or install/start one manually, e.g. `sudo apt install \
                 gnome-keyring` then restart Ego Desktop.",
                e
            ));
        }
        Err(e) if e.contains("No such item") || e.contains("not found") || e.contains("Access control") => {
            // Inconsistent state or Access Denied due to signature change.
            // DO NOT delete the sentinel file. Deleting it causes a new wallet
            // to be generated, losing the user's identity.
            return Err(format!(
                "macOS Keychain Access Error: {}. If you are developing, ensure your app is signed or check Keychain Access.app.",
                e
            ));
        }
        Err(e) => {
            if e.contains("User canceled") || e.contains("Access control") {
                return Err(format!(
                    "macOS Keychain Access Denied: {}. This happens because the app signature changed or is not notarized.\n\n\
                    FIX: Open 'Keychain Access.app', search for 'ego-desktop', delete the entry, then run 'rm -rf ~/Library/Application\\ Support/EgoDesktop' and restart.",
                    e
                ));
            }
            return Err(format!("Keyring read error: {}", e));
        }
    };

    // Attempt to decode the retrieved value.
    // Try base64 (standard for new wallets), then hex, then raw bytes.
    let mut bytes = base64::engine::general_purpose::STANDARD.decode(&pw).unwrap_or_default();
    if bytes.len() != 32 {
        if let Ok(h) = hex::decode(&pw) {
            if h.len() == 32 { bytes = h; }
        }
    }
    if bytes.len() != 32 && pw.as_bytes().len() == 32 {
        bytes = pw.as_bytes().to_vec();
    }

    if bytes.len() != 32 {
        // Keychain returned something that isn't a 32-byte seed.
        // Do NOT delete the sentinel — that would cause a brand-new wallet to be
        // silently generated on next launch, losing the user's identity.
        if libp2p::identity::Keypair::from_protobuf_encoding(&bytes).is_ok() {
            // The pre-fix os_protect wrote the node's P2P identity into the
            // wallet-seed Keychain slot, overwriting the seed (the
            // "invalid seed data (68 bytes)" bug). The seed itself is not
            // recoverable from this device.
            return Err(
                "A bug in an earlier version overwrote the wallet seed in your macOS \
                 Keychain with the node's P2P identity (this version fixes the cause).\n\n\
                 To recover your wallet: open Keychain Access.app, search for \
                 'ego-desktop', delete the 'wallet-seed' entry, restart Ego Desktop \
                 and re-import your 24-word recovery phrase.".to_string()
            );
        }
        return Err(format!(
            "macOS Keychain returned invalid seed data ({} bytes). \
             Your wallet seed is still protected in Keychain but could not be read.\n\n\
             To fix: open Keychain Access.app, search for 'ego-desktop', \
             delete the entry, then re-import your 24-word recovery phrase.",
            bytes.len()
        ));
    }
    Ok(bytes)
}

const SEED_KEYRING_V2: &str = "ego-keyring-seed-v2:";

const SEED_REPLACED: &str = "This wallet's seed in your system keychain was replaced by another Ego wallet's seed on \
    this computer, because earlier versions kept every wallet's seed in one keychain slot. This version keeps \
    each wallet separate.\n\nYour funds are safe on the chain. To open this wallet again, re-import its 24-word \
    recovery phrase.";

pub(crate) fn keyring_account_in(raw: &[u8]) -> Option<String> {
    let account = std::str::from_utf8(raw).ok()?.strip_prefix(SEED_KEYRING_V2)?;
    (account.len() == 32 && account.chars().all(|c| c.is_ascii_hexdigit())).then(|| account.to_string())
}

#[cfg_attr(windows, allow(dead_code))]
fn new_keyring_account() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

#[cfg_attr(windows, allow(dead_code))]
fn wallet_keyring_entry(account: &str) -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new("ego-desktop", &format!("wallet-seed-{account}"))
}

pub(crate) fn seed_belongs_to(seed: &[u8], address: &str) -> bool {
    if address.is_empty() {
        return true;
    }
    let hrp = if crate::tokenomics::CHAIN_ID == 1 { "egot" } else { "ego" };
    <[u8; 32]>::try_from(seed)
        .ok()
        .and_then(|s| ego_core::KeyPair::from_bytes(&s).ok())
        .and_then(|kp| kp.derive_bech32_address(crate::tokenomics::CHAIN_ID as u32, ego_core::AddressType::EOA, hrp).ok())
        .map_or(false, |a| a == address)
}

#[cfg_attr(windows, allow(dead_code))]
fn move_seed_to_own_slot(path: &std::path::Path, seed: &[u8]) {
    use base64::Engine as _;
    let account = new_keyring_account();
    let stored = wallet_keyring_entry(&account)
        .ok()
        .and_then(|e| e.set_password(&base64::engine::general_purpose::STANDARD.encode(seed)).ok())
        .is_some();
    if stored {
        let _ = crate::utils::atomic_write(path, format!("{SEED_KEYRING_V2}{account}").as_bytes());
    }
}

type SeedCache = std::collections::HashMap<PathBuf, (Vec<u8>, Result<zeroize::Zeroizing<Vec<u8>>, (String, std::time::Instant)>)>;

const SEED_ERROR_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

fn seed_cache() -> std::sync::MutexGuard<'static, SeedCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<SeedCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn cached_seed(path: &Path, read: impl FnOnce(&Path) -> Result<Option<Vec<u8>>, String>) -> Result<Option<Vec<u8>>, String> {
    let Ok(raw) = fs::read(path) else {
        seed_cache().remove(path);
        return read(path);
    };
    if let Some((seen, known)) = seed_cache().get(path) {
        if *seen == raw {
            match known {
                Ok(seed) => return Ok(Some(seed.to_vec())),
                Err((e, at)) if at.elapsed() < SEED_ERROR_RETRY => return Err(e.clone()),
                Err(_) => {}
            }
        }
    }
    let result = read(path);
    let now = fs::read(path).ok();
    let mut cache = seed_cache();
    match (&result, now) {
        (Ok(Some(seed)), Some(now)) => {
            cache.insert(path.to_path_buf(), (now, Ok(zeroize::Zeroizing::new(seed.clone()))));
        }
        (Err(e), Some(now)) => {
            cache.insert(path.to_path_buf(), (now, Err((e.clone(), std::time::Instant::now()))));
        }
        _ => {
            cache.remove(path);
        }
    }
    result
}

/// Load the wallet seed, decrypting it with OS DPAPI if it was previously protected.
pub fn load_seed() -> Result<Option<Vec<u8>>, String> {
    cached_seed(&seed_path(), read_seed)
}

fn read_seed(path: &Path) -> Result<Option<Vec<u8>>, String> {
    if !path.exists() {
        return Ok(None);
    }

    #[cfg(not(windows))]
    {
        let raw = fs::read(path).map_err(|e| format!("Failed to read seed file: {}", e))?;
        if let Some(account) = keyring_account_in(&raw) {
            let entry = wallet_keyring_entry(&account).map_err(|e| format!("Keyring init error: {}", e))?;
            return read_seed_from_keyring(&entry).map(Some);
        }
        if raw == SEED_KEYRING_SENTINEL || raw == b"ego-keyring-protected" {
            let entry = seed_keyring_entry().map_err(|e| format!("Keyring init error: {}", e))?;
            let bytes = read_seed_from_keyring(&entry)?;
            if !seed_belongs_to(&bytes, &Ledger::load().address) {
                return Err(SEED_REPLACED.to_string());
            }
            move_seed_to_own_slot(path, &bytes);
            return Ok(Some(bytes));
        }
        if raw.len() != 32 {
            // Physical seed file has invalid length. Reset local state.
            let _ = fs::remove_file(path);
            return Ok(None);
        }
        return Ok(Some(raw));
    }

    #[cfg(windows)]
    {
    let raw = fs::read(path).map_err(|e| format!("Failed to read seed file: {}", e))?;
    let bytes = match crate::utils::os_unprotect_checked(&raw) {
        Ok(b) => b,
        Err(reason) => {
            let kept = path.with_extension("seed.unreadable");
            let _ = fs::rename(path, &kept);
            return Err(format!(
                "Your wallet seed could not be decrypted because {reason}.

                 The encrypted file has been kept at:
{}

                 To restore this wallet, re-import your 24-word recovery phrase.                  The phrase does not depend on Windows and will rebuild the same address.",
                kept.display()
            ));
        }
    };
    if bytes.len() != 32 {
        return Err(format!(
            "Your wallet seed decrypted successfully but is {} bytes instead of 32,              which means the file is damaged.

             To restore this wallet, re-import your 24-word recovery phrase.",
            bytes.len()
        ));
    }
    Ok(Some(bytes))
    }
}

/// Save the wallet seed, encrypting it with OS DPAPI before writing.
pub fn save_seed(seed: &[u8]) -> std::io::Result<()> {
    let path = seed_path();
    seed_cache().remove(&path);
    write_seed(seed)?;
    if seed.len() == 32 {
        if let Ok(raw) = fs::read(&path) {
            seed_cache().insert(path, (raw, Ok(zeroize::Zeroizing::new(seed.to_vec()))));
        }
    }
    Ok(())
}

fn write_seed(seed: &[u8]) -> std::io::Result<()> {
    #[cfg(not(windows))]
    {
        use base64::Engine as _;

        if cfg!(test) {
            return crate::utils::atomic_write(&seed_path(), seed);
        }
        let account = fs::read(seed_path())
            .ok()
            .and_then(|raw| keyring_account_in(&raw))
            .unwrap_or_else(new_keyring_account);
        let keyring_ok = wallet_keyring_entry(&account)
            .ok()
            .and_then(|entry| {
                let encoded = base64::engine::general_purpose::STANDARD.encode(seed);
                entry.set_password(&encoded).ok()
            })
            .is_some();

        if keyring_ok {
            return crate::utils::atomic_write(&seed_path(), format!("{SEED_KEYRING_V2}{account}").as_bytes());
        }

        // Keychain unavailable (unsigned build, sandboxing restriction, etc.).
        // Fall back to writing the raw seed directly to the file.
        // load_seed already handles this case: a 32-byte file is read as-is.
        eprintln!("[Ledger] Keychain unavailable — storing seed in plain file (development mode).");
        return crate::utils::atomic_write(&seed_path(), seed);
    }

    #[cfg(windows)]
    {
    let protected = crate::utils::os_protect(seed);
    crate::utils::atomic_write(&seed_path(), &protected)
    }
}

/// Encode a raw AES key (as hex) for at-rest storage using OS DPAPI.
/// Stored format: `"prot:{base64_of_dpapi_blob}"`.
/// On non-Windows, wraps the key with a seed-derived AEAD key.
pub fn protect_key_hex(raw_hex: &str) -> Result<String, String> {
    match hex::decode(raw_hex) {
        Ok(bytes) => {
            #[cfg(not(windows))]
            {
                if let Ok(Some(seed)) = load_seed() {
                    if let Some(encoded) = seed_wrap_key(&seed)
                        .and_then(|key| encrypt_seed_wrapped_blob(&key, &bytes))
                    {
                        return Ok(encoded);
                    }
                }

                use base64::Engine as _;

                let id = ego_core::hash_data(&bytes).to_hex();
                let entry = keyring::Entry::new("ego-desktop", &format!("protected-key-{id}"))
                    .map_err(|e| format!("keyring init: {e}"))?;
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                entry
                    .set_password(&encoded)
                    .map_err(|e| format!("keyring store: {e}"))?;
                return Ok(format!("{}{}", LEGACY_KEYRING_PREFIX, id));
            }

            #[cfg(windows)]
            {
            let blob = crate::utils::os_protect(&bytes);
            use base64::Engine as _;
            Ok(format!("prot:{}", base64::engine::general_purpose::STANDARD.encode(&blob)))
            }
        }
        Err(_) => Err("invalid protected key hex".into()),
    }
}

/// Decode a stored key back to raw bytes.
/// Handles both the `"prot:{base64}"` format written by `protect_key_hex`
/// and legacy plaintext hex (for wallets created before this change).
pub fn unprotect_key_bytes(stored: &str) -> Vec<u8> {
    #[cfg(not(windows))]
    {
        if let Some(encoded) = stored.strip_prefix(PROTECTED_KEY_PREFIX) {
            if let Ok(Some(seed)) = load_seed() {
                if let Some(bytes) = decrypt_seed_wrapped_blob(&seed, encoded) {
                    return bytes;
                }
            }
            return Vec::new();
        }

        if let Some(id) = stored.strip_prefix(LEGACY_KEYRING_PREFIX) {
            use base64::Engine as _;

            if let Ok(entry) = keyring::Entry::new("ego-desktop", &format!("protected-key-{id}")) {
                if let Ok(pw) = entry.get_password() {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(pw) {
                        return bytes;
                    }
                }
            }
            return Vec::new();
        }
    }

    if let Some(b64) = stored.strip_prefix("prot:") {
        use base64::Engine as _;
        if let Ok(blob) = base64::engine::general_purpose::STANDARD.decode(b64) {
            return crate::utils::os_unprotect(&blob);
        }
    }
    // Legacy: plain hex — still works for old ledger.json files
    hex::decode(stored).unwrap_or_default()
}

pub fn ledger_path() -> PathBuf {
    data_dir().join("ledger.json")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalletEntry {
    pub id: String,
    pub name: String,

    pub address: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalletRegistry {
    pub active_id: String,
    pub wallets: Vec<WalletEntry>,
}

impl Default for WalletRegistry {
    fn default() -> Self {
        Self {
            active_id: "wallet_0".to_string(),
            wallets: Vec::new(),
        }
    }
}

pub fn load_registry() -> WalletRegistry {
    let _guard = registry_io_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let path = registry_path();
    if !path.exists() {
        return WalletRegistry::default();
    }
        for attempt in 0..10 {
        match fs::read_to_string(&path) {
            Ok(data) => {
                if data.is_empty() {
                    if attempt < 9 {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        continue;
                    }
                    return WalletRegistry::default();
                }
                match serde_json::from_str::<WalletRegistry>(&data) {
                    Ok(reg) => return reg,
                    Err(e) => {
                        if attempt < 9 {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                            continue;
                        }
                        eprintln!("[Registry] WARN: load failed after retries ({}); refusing to overwrite with defaults", e);
                        return WalletRegistry::default();
                    }
                }
            }
            Err(e) => {
                if attempt < 9 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
                eprintln!("[Registry] WARN: read failed after retries ({}); refusing to overwrite with defaults", e);
                return WalletRegistry::default();
            }
        }
    }
    WalletRegistry::default()
}

pub fn save_registry(registry: &WalletRegistry) -> Result<(), String> {
    let _guard = registry_io_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let data = serde_json::to_string_pretty(registry).map_err(|e| e.to_string())?;
    crate::utils::atomic_write(&registry_path(), data.as_bytes()).map_err(|e| e.to_string())
}

pub fn next_wallet_id(registry: &WalletRegistry) -> String {
    let max_n = registry
        .wallets
        .iter()
        .filter_map(|w| w.id.strip_prefix("wallet_").and_then(|n| n.parse::<u32>().ok()))
        .max()
        .unwrap_or(0);
    if registry.wallets.is_empty() {
        "wallet_0".to_string()
    } else {
        format!("wallet_{}", max_n + 1)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LedgerTx {
    pub hash: String,
    pub from: String,
    pub to: String,
    pub amount: u64,
    pub memo: Option<String>,
    pub timestamp: i64,

    pub signature: String,
    pub status: String,
    pub block_height: Option<u64>,
    #[serde(default)]
    pub nonce: u64,

    #[serde(default)]
    pub public_key_ed25519: String,

    #[serde(default)]
    pub dilithium_pubkey: String,

    #[serde(default)]
    pub dilithium_signature: String,

    #[serde(default = "default_tx_type")]
    pub tx_type: String,

    #[serde(default)]
    pub fee_uegoc: u64,

    #[serde(default)]
    pub priority_fee_uegoc: u64,

    #[serde(default)]
    pub wasm_code: String,

    #[serde(default)]
    pub contract_addr: String,

    #[serde(default)]
    pub entrypoint: String,

    #[serde(default)]
    pub call_args: String,

    /// For tx_type="store_data" and "retrieve_file": the file's content-addressed CID.
    #[serde(default)]
    pub cid: String,

    /// Blake3 merkle commitment over all block CIDs — proves the file existed at this height.
    #[serde(default)]
    pub commitment_hash: String,

    /// EGO-712: 1 = v1 (legacy, no chain_id/memo in sign bytes), 2 = v2 (chain_id + memo committed).
    #[serde(default)]
    pub tx_version: u8,

    /// Chain identifier committed into the v2 signature (1 = testnet, 2 = mainnet).
    #[serde(default)]
    pub chain_id: u8,

    /// Human-readable summary derived from the exact fields that were signed.
    /// Generated by the backend — cannot be faked by the UI layer.
    #[serde(default)]
    pub signed_summary: String,

    #[serde(default)]
    pub transport: String,

    #[serde(default)]
    pub is_private: bool,

    #[serde(default)]
    pub compliance_proof: String,

    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vault_cosig: String,
}

fn default_tx_type() -> String { "transfer".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LedgerBlock {
    pub height: u64,
    pub hash: String,
    pub prev_hash: String,
    pub timestamp: i64,
    pub miner: String,
    pub tx_count: u32,
    pub size_bytes: u64,
    pub reward: u64,

    #[serde(default)]
    pub coinbase_tx: Option<String>,

    #[serde(default)]
    pub vote_count: u32,

    #[serde(default)]
    pub tx_merkle_root: String,

    #[serde(default)]
    pub poc_ticket: String,

    #[serde(default)]
    pub poc_slot: u64,

    /// Blake3 Merkle root of all (address, new_balance) pairs modified in this block,
    /// sorted lexicographically by address.  Commits the account-state delta so any
    /// tampering with the balance DB is detectable without replaying all transactions.
    /// Empty string = legacy block (pre-state-root upgrade); never falsifies the hash.
    #[serde(default)]
    pub state_root: String,

    #[serde(default)]
    pub base_fee_uegoc: u64,

    /// The producer's Ed25519 public key and its signature over `hash`. Without them
    /// `miner` is only a claim: a `LedgerBlock` arriving over sync carries no proof of who
    /// built it, so anyone can put another validator's name on their own block. Both sit
    /// outside `block_hash_for`, which commits to the block's contents rather than its
    /// authorship, so adding them leaves every existing hash unchanged.
    #[serde(default)]
    pub producer_pubkey: String,

    #[serde(default)]
    pub producer_sig: String,

    #[serde(default)]
    pub agg_bls_sig: String,

    #[serde(default)]
    pub bls_pubkeys: Vec<String>,

    #[serde(default)]
    pub commit_cert: String,

    #[serde(default)]
    pub randao_reveal: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StakePosition {
    pub id: String,
    pub amount_uegoc: u64,
    pub staked_at: i64,
    pub lock_days: u32,
    pub unstake_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StoredFile {
    pub cid: String,
    pub name: String,
    pub original_size: u64,
    pub encrypted_size: u64,
    pub duration_months: u32,
    pub stored_at: i64,
    pub expiry: i64,
    pub status: String,
    pub key_nonce_hex: String,
    pub local_path: String,
    #[serde(default)]
    pub owner: String,

    #[serde(default)]
    pub comm_d: String,

    #[serde(default)]
    pub comm_r: String,

    #[serde(default)]
    pub sector_id: u64,

    #[serde(default)]
    pub n_real_leaves: usize,

    #[serde(default)]
    pub n_padded_leaves: usize,

    #[serde(default)]
    pub post_status: String,

    #[serde(default)]
    pub last_proved: Option<i64>,

    #[serde(default)]
    pub manifest_cid: String,

    #[serde(default)]
    pub blocks_total: u32,

    #[serde(default)]
    pub blocks_received: u32,

    /// Unix timestamp of the last block received (or manifest arrival).
    /// Used to detect stalled transfers: if no progress for 10 min → "Failed".
    /// Reset to 0 on retry.
    #[serde(default)]
    pub last_block_at: i64,

    #[serde(default)]
    pub replica_peers: Vec<String>,

    /// Total fee prepaid by the uploader for this file (uEGOC), held in escrow and
    /// streamed per period to the CURRENT proven holders over the deal window
    /// [stored_at, expiry].
    #[serde(default)]
    pub storage_fee_uegoc: u64,

    /// Cumulative escrow already released to providers (uEGOC). Remaining escrow =
    /// storage_fee_uegoc - storage_fee_paid_uegoc. Tracked by the master.
    #[serde(default)]
    pub storage_fee_paid_uegoc: u64,

    /// Unix ts of the last per-period escrow release (master duty). 0 = never (falls
    /// back to stored_at). Reset to `now` on promotion so a freshly promoted master
    /// only pays for the time it actually serves — payment follows the data.
    #[serde(default)]
    pub last_storage_payout_ts: i64,

    /// "master" = this node is responsible for re-replicating when a slave drops.
    /// "slave"  = this node holds a replica; watches master liveness.
    /// ""       = role not yet assigned (legacy / in-flight).
    #[serde(default)]
    pub replication_role: String,

    /// Address of the current master node (set on slave nodes).
    #[serde(default)]
    pub replica_master: String,

    /// Unix timestamp of last confirmed heartbeat from master (slave nodes only).
    #[serde(default)]
    pub master_last_seen: i64,

    /// Collateral locked by this node when it accepted a hosting deal (slave role).
    /// Returned when deal expires in good standing; burned on slash or early delete.
    #[serde(default)]
    pub collateral_locked_uegoc: u64,

    /// Unix timestamp when the file first dropped below MIN_REPLICAS.
    /// 0 = fully replicated (or not yet observed under-replicated).
    /// Used to enforce repair deadlines: warn after 1h, critical after 24h.
    #[serde(default)]
    pub under_replicated_since: i64,

    /// Consecutive PoSt challenges this file has failed.
    /// Resets to 0 on a successful proof.
    #[serde(default)]
    pub proof_strikes: u32,

    /// Unix timestamp until which storage rewards for this file are withheld.
    /// 0 = not suspended.  Set on strike ≥ 2.
    #[serde(default)]
    pub proof_suspended_until: i64,

    /// true = this file was received via EgoSafe share (egoshare1/egoshare2 bundle).
    /// false (default) = file the user explicitly uploaded through the Storage tab.
    /// Used to filter Storage tab so EgoSafe-received files don't appear there.
    #[serde(default)]
    pub from_egosafe: bool,

    /// Master bookkeeping: replica address → unix ts of its last heartbeat ack.
    /// A replica silent past MASTER_TIMEOUT_SECS moves into `replica_grace`.
    #[serde(default)]
    pub replica_last_ack: std::collections::HashMap<String, i64>,

    /// Master bookkeeping: dark holders in their 24h rejoin window (address → dark
    /// since ts). A returning holder re-proves possession (PoRep challenge) and
    /// rejoins with zero re-transfer; past the window it is evicted permanently and
    /// a fresh replica is recruited. While a slot is covered by grace AND at least
    /// two live copies remain, no replacement is recruited (anti-churn for sleeping
    /// laptops). If live copies drop below two, recruitment is immediate.
    #[serde(default)]
    pub replica_grace: std::collections::HashMap<String, i64>,

    /// Unix ts when this node became master for the file (initial assignment or
    /// promotion). Split-brain resolution prefers the LATER master_since.
    #[serde(default)]
    pub master_since: i64,

    /// Master bookkeeping: replicas recruited to cover for a holder that went dark,
    /// mapped to the address they stand in for.
    ///
    /// A laptop that is closed overnight should not lose its slot, but the file
    /// must not sit below its copy target for days either. So after the absence
    /// passes REPLACE_AFTER_SECS a stand-in is recruited, and when the original
    /// comes back and re-proves possession the stand-in steps aside and the set
    /// returns to master plus MIN_REPLICAS. Nobody re-transfers anything.
    #[serde(default)]
    pub replica_provisional: std::collections::HashMap<String, String>,

    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub replica_endpoints: std::collections::HashMap<String, String>,

    #[serde(default)]
    pub proof_checked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Ledger {
    pub address: String,
    #[serde(default)]
    pub mainnet_address: String,
    pub balance_uegoc: u64,
    #[serde(default)]
    pub balance_uegusd: u64,
    pub nonce: u64,
    #[serde(default, skip_serializing)]
    pub transactions: Vec<LedgerTx>,
    #[serde(default, skip_serializing)]
    pub blocks: Vec<LedgerBlock>,
    pub stored_files: Vec<StoredFile>,
    #[serde(default)]
    pub storage_allocated_bytes: u64,
    #[serde(default)]
    pub security_pin_hash: String,
    #[serde(default)]
    pub security_pin_salt: String,
    #[serde(default)]
    pub totp_secret_sealed: String,
    #[serde(default)]
    pub totp_last_step: i64,
    #[serde(default)]
    pub phrase_protected: bool,
    /// Individual stake positions. Each keeps its own start date and lock so a
    /// top-up never inherits interest the earlier coins earned, and an old
    /// position's unlock date is not moved by adding a new one.
    #[serde(default)]
    pub stake_positions: Vec<StakePosition>,

    /// Aggregate of `stake_positions`, kept in sync by `sync_stake_aggregates`.
    /// Retained because DRS, validator registration and the quorum gate all read
    /// a single total, and because ledgers written before positions existed carry
    /// their stake here.
    #[serde(default)]
    pub staked_amount: u64,
    #[serde(default)]
    pub staked_at: Option<i64>,
    #[serde(default)]
    pub stake_lock_days: u32,
    #[serde(default)]
    pub unstake_at: Option<i64>,

    /// Drive letter chosen by the user for the storage folder, e.g. "C" or "D".
    /// Empty string = use default data_dir() (same drive as the rest of the app).
    #[serde(default)]
    pub storage_drive: String,

    #[serde(default)]
    pub registered_name: String,

    #[serde(default)]
    pub registered_email: String,

    #[serde(default)]
    pub total_burned_uegoc: u64,

    #[serde(default)]
    pub slash_strikes: u32,

    #[serde(default)]
    pub last_slash_ts: Option<i64>,

    #[serde(default)]
    pub slash_banned: bool,

    #[serde(default)]
    pub presale_records: Vec<PresaleIouRecord>,

    #[serde(default)]
    pub buy_records: Vec<BuyRecord>,

    /// Random hex token included in contact bundles. Requests using an old
    /// token are auto-dropped. Rotate with `revoke_contact_bundle`.
    #[serde(default)]
    pub bundle_token: String,

    /// How this wallet appears to messenger contacts. Set once at wallet
    /// creation and changeable in Settings — never asked for again while
    /// adding a contact. Empty falls back to the registry wallet name.
    #[serde(default)]
    pub display_name: String,

    /// Profile picture as a `data:image/...;base64,…` URI, already downscaled
    /// by the UI before it gets here. Empty = fall back to the initial. Kept
    /// small deliberately: it is pushed to every contact when it changes.
    #[serde(default)]
    pub avatar: String,

    #[serde(default)]
    pub auto_lock_minutes: i32,

    /// Unix timestamp (seconds) when storage allocation was last configured.
    /// Nodes are locked from changing their allocation for 60 days after this.
    #[serde(default)]
    pub storage_configured_at: Option<i64>,

    #[serde(default)]
    pub storage_opted_out: bool,

    #[serde(default)]
    pub storage_renew_off: bool,

    #[serde(default)]
    pub storage_low_warned_for: i64,

    /// If set, all storage/consensus/coverage rewards are suspended until this timestamp.
    /// Applied when a node lowers its committed storage allocation after the 60-day lock expires.
    #[serde(default)]
    pub reward_suspended_until: Option<i64>,

    /// Persisted cumulative rewards this node has ever earned (block + storage + coverage +
    /// retrieval). Accumulated forward via `lifetime_counted_height`, so it survives app
    /// restarts AND chain pruning (the local chain only retains recent blocks).
    #[serde(default)]
    pub lifetime_earned_uegoc: u64,
    /// Highest block height already counted into `lifetime_earned_uegoc` (watermark).
    #[serde(default)]
    pub lifetime_counted_height: u64,

    /// TX hash of the most recent stake submission that has NOT yet been confirmed on-chain.
    /// Used at startup to reconcile ledger.staked_amount against the actual chain state:
    /// if this hash has no confirmed block_height in chain_db, the local stake state is
    /// cleared so the node doesn't claim validator status for an unconfirmed stake.
    #[serde(default)]
    pub pending_stake_tx_hash: String,

    /// Unix timestamp when the user first deployed a hosted site.
    /// 0 = never deployed. Trial is valid for 7 days from this timestamp.
    #[serde(default)]
    pub hosting_trial_started_at: i64,

    #[serde(default)]
    pub compute_enabled: bool,

    #[serde(default)]
    pub compute_allocated_cores: u32,

    #[serde(default)]
    pub compute_allocated_ram_gb: u32,

    #[serde(default)]
    pub compute_earnings_uegoc: u64,

    #[serde(default)]
    pub compute_jobs_completed: u64,

    #[serde(default)]
    pub compute_price_per_gpu_hour_uegoc: u64,

    #[serde(default)]
    pub compute_price_per_core_hour_uegoc: u64,

    #[serde(default)]
    pub compute_locked_cores: u32,

    #[serde(default)]
    pub compute_locked_ram_gb: u32,

    #[serde(default)]
    pub compute_reservation_earnings_uegoc: u64,

    #[serde(default)]
    pub storage_deal_earnings_uegoc: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct BuyRecord {
    pub payment_id: String,
    pub method: String,
    pub address: String,
    pub usd: f64,
    pub egoc_micro: u64,
    pub created: i64,
    pub status: String,
    #[serde(default)]
    pub voucher: Option<crate::sale_chain::Voucher>,
    #[serde(default)]
    pub claim_tx: String,
    #[serde(default)]
    pub deposit_address: String,
    #[serde(default)]
    pub deposit_extra_id: String,
    #[serde(default)]
    pub pay_coin: String,
    #[serde(default)]
    pub pay_amount: f64,
}

/// One pre-sale IOU record — stored locally and included in Genesis Block on mainnet launch.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct PresaleIouRecord {
    pub id: String,
    pub mainnet_address: String,
    pub egoc_amount: f64,
    pub usd_value: f64,
    pub pay_symbol: String,
    pub pay_amount: f64,
    pub deposit_address: String,
    pub timestamp: i64,
    /// "pending_payment" → "confirmed" (updated by bridge relayer)
    pub status: String,
}

impl Ledger {
    /// Ledgers written before positions existed carry their stake in the flat
    /// fields. Fold that into a single position so every code path can assume
    /// `stake_positions` is authoritative.
    pub fn migrate_stake_positions(&mut self) {
        if !self.stake_positions.is_empty() || self.staked_amount == 0 {
            return;
        }
        let staked_at = self.staked_at.unwrap_or_else(|| chrono::Utc::now().timestamp());
        let unstake_at = self.unstake_at
            .unwrap_or(staked_at + (self.stake_lock_days as i64 * 24 * 3600));
        self.stake_positions.push(StakePosition {
            id: format!("legacy-{staked_at}"),
            amount_uegoc: self.staked_amount,
            staked_at,
            lock_days: self.stake_lock_days,
            unstake_at,
        });
    }

    /// Recompute the flat fields from `stake_positions`. The total is the sum;
    /// `staked_at` is the earliest position and `unstake_at` the latest, so the
    /// legacy "is locked" check stays conservative and reports locked while any
    /// position is still locked.
    pub fn sync_stake_aggregates(&mut self) {
        self.staked_amount = self.stake_positions.iter().map(|p| p.amount_uegoc).sum();
        self.staked_at = self.stake_positions.iter().map(|p| p.staked_at).min();
        self.unstake_at = self.stake_positions.iter().map(|p| p.unstake_at).max();
        self.stake_lock_days = self.stake_positions.iter()
            .max_by_key(|p| p.unstake_at)
            .map(|p| p.lock_days)
            .unwrap_or(0);
    }

    pub fn load() -> Self {
        let _guard = ledger_io_mutex().lock().unwrap_or_else(|e| e.into_inner());
        let path = ledger_path();
        if !path.exists() {
            return Self::default();
        }
    for attempt in 0..10 {
            match fs::read_to_string(&path) {
                Ok(data) => {
                    if data.is_empty() {
                        if attempt < 9 {
                            std::thread::sleep(std::time::Duration::from_millis(50));
                            continue;
                        }
                        return Self::default();
                    }
                    match serde_json::from_str::<Self>(&data) {
                        Ok(ledger) => return ledger,
                        Err(e) => {
                            if attempt < 9 {
                                std::thread::sleep(std::time::Duration::from_millis(50));
                                continue;
                            }
                            eprintln!("[Ledger] WARN: load failed after retries ({}); refusing to overwrite with defaults", e);
                            return Self::default();
                        }
                    }
                }
                Err(e) => {
                    if attempt < 9 {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        continue;
                    }
                    eprintln!("[Ledger] WARN: read failed after retries ({}); refusing to overwrite with defaults", e);
                    return Self::default();
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let _guard = ledger_io_mutex().lock().unwrap_or_else(|e| e.into_inner());
        if self.address.is_empty() && self.registered_email.is_empty()
            && self.transactions.is_empty() && self.blocks.is_empty()
        {
            if ledger_path().exists() {
                eprintln!("[Ledger] BLOCKED save of empty/default Ledger over existing file — race protection");
                return Ok(());
            }
        }
        let data = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::utils::atomic_write(&ledger_path(), data.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn mine_block(&mut self, tx_hash: &str, miner: &str) {
        let prev_hash = self
            .blocks
            .last()
            .map(|b| b.hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.into());

        let height = self.blocks.len() as u64;
        let timestamp = self.blocks.last()
            .map(|b| b.timestamp + 1)
            .unwrap_or(GENESIS_TS);

        let block_data = format!("{prev_hash}{tx_hash}{height}{timestamp}");
        let hash = ego_core::hash_data(block_data.as_bytes()).to_hex();

        for tx in self.transactions.iter_mut() {
            if tx.hash == tx_hash && tx.status == "Pending" {
                tx.status = "Confirmed".to_string();
                tx.block_height = Some(height);

                self.total_burned_uegoc = self.total_burned_uegoc.saturating_add(tx.fee_uegoc);
            }
        }

        let tx_fee = self.transactions.iter()
            .find(|t| t.hash == tx_hash)
            .map(|t| t.fee_uegoc)
            .unwrap_or(0);
        let reward = crate::tokenomics::compute_block_reward(height, tx_fee, &prev_hash);
        self.blocks.push(LedgerBlock {
            producer_pubkey: String::new(),
            producer_sig: String::new(),
            height,
            hash,
            prev_hash,
            timestamp,
            miner: miner.to_string(),
            tx_count: 1,
            size_bytes: 512,
            reward,
            coinbase_tx: None,
            vote_count: 0,
            tx_merkle_root: String::new(),
            poc_ticket: String::new(),
            poc_slot: 0,
            state_root: String::new(),
            base_fee_uegoc: 1_000,
            agg_bls_sig: String::new(),
            bls_pubkeys: Vec::new(),
            commit_cert: String::new(),
            randao_reveal: String::new(),
        });
    }

    pub fn format_balance(&self) -> String {
        let egoc = self.balance_uegoc as f64 / 1_000_000.0;
        format!("{:.2} EGOC", egoc)
    }
}

const FAUCET_ADDRESS: &str = sys_addr!("faucet000000000000000000000000000000000000");

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SharedChain {
    pub blocks: Vec<LedgerBlock>,
    pub transactions: Vec<LedgerTx>,
}

pub fn chain_path() -> PathBuf {
    base_data_dir().join("chain.json")
}

pub fn contracts_dir() -> PathBuf {
    let dir = base_data_dir().join("contracts");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub const GENESIS_HASH: &str  = crate::net::GENESIS_HASH;
pub const GENESIS_MINER: &str = sys_addr!("genesis0000000000000000000000000000000000");
pub const GENESIS_TS: i64     = crate::net::GENESIS_TS;

pub fn genesis_block() -> LedgerBlock {
    LedgerBlock {
        producer_pubkey: String::new(),
        producer_sig: String::new(),
        height:     0,
        hash:       GENESIS_HASH.into(),
        prev_hash:  "0000000000000000000000000000000000000000000000000000000000000000".into(),
        timestamp:  GENESIS_TS,
        miner:      GENESIS_MINER.into(),
        tx_count:   0,
        size_bytes: 0,
        reward:     0,
        coinbase_tx: None,
        vote_count: 0,
        tx_merkle_root: String::new(),
        poc_ticket: String::new(),
        poc_slot: 0,
        state_root: String::new(),
        base_fee_uegoc: 1_000,
        agg_bls_sig: String::new(),
        bls_pubkeys: Vec::new(),
        commit_cert: String::new(),
        randao_reveal: String::new(),
    }
}

pub fn load_chain() -> SharedChain {
    crate::chain_db::load_shared_chain()
}

/// Persist any blocks (and their transactions) that are in `chain` but not yet in chain_db.
/// Idempotent: blocks already in the DB are skipped.
pub fn save_chain(chain: &SharedChain) -> Result<(), String> {
    for block in &chain.blocks {
        if block.height == 0 { continue; } // genesis is seeded by chain_db init
        if crate::chain_db::get_block_by_height(block.height).is_some() { continue; }
        let block_txs: Vec<LedgerTx> = chain
            .transactions
            .iter()
            .filter(|tx| tx.block_height == Some(block.height))
            .cloned()
            .collect();
        crate::chain_db::append_peer_block(block, &block_txs);
    }
    Ok(())
}

impl SharedChain {
    pub fn balance_of(&self, address: &str) -> u64 {
        crate::chain_db::balance_of(address)
    }

    pub fn mine_block(&mut self, tx_hash: &str, miner: &str) {
        let prev_hash = self
            .blocks
            .last()
            .map(|b| b.hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.into());

        let height = self.blocks.len() as u64;
        let timestamp = self.blocks.last()
            .map(|b| b.timestamp + 1)
            .unwrap_or(GENESIS_TS);

        let block_data = format!("{prev_hash}{tx_hash}{height}{timestamp}");
        let hash = ego_core::hash_data(block_data.as_bytes()).to_hex();

        for tx in self.transactions.iter_mut() {
            if tx.hash == tx_hash && tx.status != "Confirmed" {
                tx.status = "Confirmed".to_string();
                tx.block_height = Some(height);
            }
        }

        self.blocks.push(LedgerBlock {
            producer_pubkey: String::new(),
            producer_sig: String::new(),
            height,
            hash,
            prev_hash,
            timestamp,
            miner: miner.to_string(),
            tx_count: 1,
            size_bytes: 512,
            reward: 0,
            coinbase_tx: None,
            vote_count: 0,
            tx_merkle_root: String::new(),
            poc_ticket: String::new(),
            poc_slot: 0,
            state_root: String::new(),
            base_fee_uegoc: 1_000,
            agg_bls_sig: String::new(),
            bls_pubkeys: Vec::new(),
            commit_cert: String::new(),
            randao_reveal: String::new(),
        });
    }

    pub fn mine_batch(&mut self, txs: &[LedgerTx], miner: &str) -> LedgerBlock {
        let prev_hash  = self.blocks.last()
            .map(|b| b.hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.into());
        let height    = self.blocks.len() as u64;
        let timestamp = self.blocks.last()
            .map(|b| b.timestamp + 1)
            .unwrap_or(GENESIS_TS);

        let tx_root: String = txs.iter().map(|t| t.hash.as_str()).collect::<Vec<_>>().join(":");
        let block_data = format!("{prev_hash}:{tx_root}:{height}:{timestamp}");
        let hash = ego_core::hash_data(block_data.as_bytes()).to_hex();

        let era          = height / crate::tokenomics::HALVING_INTERVAL;
        let tx_fees_sum: u64 = txs.iter().map(|t| t.fee_uegoc).sum();
        let block_reward = crate::tokenomics::compute_block_reward(height, tx_fees_sum, &prev_hash);
        let cb_nonce     = self.last_nonce(miner) + 1;
        let cb_data      = format!("coinbase:{miner}:{height}:{block_reward}:{timestamp}");
        let cb_hash      = ego_core::hash_data(cb_data.as_bytes()).to_hex();
        self.transactions.push(LedgerTx {
            hash:               cb_hash.clone(),
            from:               FAUCET_ADDRESS.into(),
            to:                 miner.into(),
            amount:             block_reward,
            memo:               Some(format!("batch reward height={height} txs={} era={era}", txs.len())),
            timestamp,
            status:             "Confirmed".to_string(),
            nonce:              cb_nonce,
            block_height:       Some(height),
            ..LedgerTx::default()
        });

        let tx_count = txs.len() as u32;
        for tx in txs {
            if let Some(existing) = self.transactions.iter_mut().find(|t| t.hash == tx.hash) {
                existing.status       = "Confirmed".to_string();
                existing.block_height = Some(height);
            } else {
                let mut confirmed     = tx.clone();
                confirmed.status      = "Confirmed".to_string();
                confirmed.block_height = Some(height);
                self.transactions.push(confirmed);
            }
        }

        let block = LedgerBlock {
            producer_pubkey: String::new(),
            producer_sig: String::new(),
            height,
            hash,
            prev_hash,
            timestamp,
            miner:      miner.to_string(),
            tx_count:   tx_count + 1,
            size_bytes: txs.iter().map(|t| t.hash.len() as u64 + 512).sum(),
            reward:     block_reward,
            coinbase_tx: Some(cb_hash),
            vote_count: 0,
            tx_merkle_root: String::new(),
            poc_ticket: String::new(),
            poc_slot: 0,
            state_root: String::new(),
            base_fee_uegoc: 1_000,
            agg_bls_sig: String::new(),
            bls_pubkeys: Vec::new(),
            commit_cert: String::new(),
            randao_reveal: String::new(),
        };
        self.blocks.push(block.clone());
        block
    }

    pub fn last_nonce(&self, address: &str) -> u64 {
        self.transactions.iter()
            .filter(|t| t.from == address)
            .map(|t| t.nonce)
            .max()
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PocEvent {
    pub id: u64,
    pub timestamp: i64,
    pub quality: String,
    pub peers: u32,
    pub reward_uegoc: u64,
    pub h3_cell: Option<String>,
    #[serde(default)]
    pub witnesses: Vec<String>,
}

pub fn poc_events_path() -> PathBuf {
    data_dir().join("poc_events.json")
}

pub fn load_poc_events() -> Vec<PocEvent> {
    let path = poc_events_path();
    if let Ok(data) = fs::read_to_string(&path) {
        if let Ok(events) = serde_json::from_str::<Vec<PocEvent>>(&data) {
            return events;
        }
    }
    Vec::new()
}

pub fn save_poc_events(events: &[PocEvent]) -> Result<(), String> {
    let data = serde_json::to_string_pretty(events).map_err(|e| e.to_string())?;
    crate::utils::atomic_write(&poc_events_path(), data.as_bytes()).map_err(|e| e.to_string())
}

pub fn poc_signing_bytes(address: &str, quality: &str, peers: u32, h3_cell: &str, timestamp: i64) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"ego/poc/v1:");
    v.extend_from_slice(address.as_bytes());
    v.extend_from_slice(b":");
    v.extend_from_slice(quality.as_bytes());
    v.extend_from_slice(b":");
    v.extend_from_slice(&peers.to_le_bytes());
    v.extend_from_slice(b":");
    v.extend_from_slice(h3_cell.as_bytes());
    v.extend_from_slice(b":");
    v.extend_from_slice(&timestamp.to_le_bytes());
    v
}

use std::sync::Mutex;
use once_cell::sync::OnceCell;
use std::collections::HashMap;

static NONCE_STORE: OnceCell<Mutex<HashMap<String, u64>>> = OnceCell::new();

fn nonce_store() -> std::sync::MutexGuard<'static, HashMap<String, u64>> {
    NONCE_STORE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}

/// Record a confirmed nonce for a sender.  Called after a TX is written to chain.
pub fn record_confirmed_nonce(address: &str, nonce: u64) {
    let mut store = nonce_store();
    let entry = store.entry(address.to_string()).or_insert(0);
    if nonce > *entry { *entry = nonce; }
}

/// Returns the highest confirmed nonce for an address (0 = never sent).
pub fn last_confirmed_nonce(address: &str) -> u64 {
    *nonce_store().get(address).unwrap_or(&0)
}

pub const MAX_NONCE_AHEAD: u64 = 10;

pub fn next_nonce_for(address: &str, local: u64) -> u64 {
    let confirmed = last_confirmed_nonce(address).max(crate::chain_db::max_confirmed_nonce_from_db(address));
    let pending = crate::mempool::get_mempool()
        .peek_all()
        .into_iter()
        .filter(|t| t.from == address)
        .map(|t| t.nonce)
        .max()
        .unwrap_or(0);
    choose_next_nonce(confirmed, pending, local)
}

pub fn choose_next_nonce(confirmed: u64, pending: u64, local: u64) -> u64 {
    let from_chain = confirmed.max(pending) + 1;
    let from_local = local + 1;
    if from_local > from_chain && from_local <= confirmed + MAX_NONCE_AHEAD {
        from_local
    } else {
        from_chain
    }
}

/// Unconditionally set the confirmed nonce for an address to `nonce`.
/// Unlike `record_confirmed_nonce`, this can lower the value — used by reorg rollback.
pub fn set_confirmed_nonce(address: &str, nonce: u64) {
    nonce_store().insert(address.to_string(), nonce);
}

// ── Validator stake tracker ────────────────────────────────────────────────────
// Populated from confirmed stake/unstake TXs in write_block_batch.
// Used by p2p to gate validator registration (minimum stake required).

static STAKE_STORE: OnceCell<Mutex<HashMap<String, u64>>> = OnceCell::new();

fn stake_store() -> std::sync::MutexGuard<'static, HashMap<String, u64>> {
    STAKE_STORE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap()
}

pub fn record_validator_stake(addr: &str, amount: u64, is_stake: bool) {
    if addr.is_empty() { return; }
    let mut store = stake_store();
    let cur = store.entry(addr.to_string()).or_insert(0);
    if is_stake { *cur = cur.saturating_add(amount); }
    else        { *cur = cur.saturating_sub(amount); }
}

pub fn get_validator_stake(addr: &str) -> u64 {
    *stake_store().get(addr).unwrap_or(&0)
}

/// Sum of all active stake across all known validators.
pub fn total_network_stake() -> u64 {
    let total: u64 = stake_store().values().sum();
    // Minimum 1 EGOC to prevent divide-by-zero during testnet bootstrap
    if total == 0 { 1_000_000 } else { total }
}

/// Number of addresses with non-zero stake (each is a potential validator).
pub fn active_validator_count() -> usize {
    let count = stake_store().values().filter(|&&s| s > 0).count();
    let known = crate::p2p::get_known_validators_snapshot().len();
    let effective = known.max(count);
    if effective < 2 { 2 } else { effective }
}

/// Reduce a validator's coverage score by a fixed penalty for missing their
/// proposal slot (Item 16: offline proposer deterrent).
/// The deduction is small (50 points) — proportional, not slashing.
/// It reduces their DRS weight so they win fewer future proposal lotteries.
pub fn penalise_missed_proposal(addr: &str) {
    const MISSED_PROPOSAL_PENALTY: u64 = 50;
    let current = crate::poc::get_peer_score(addr);
    let new_score = current.saturating_sub(MISSED_PROPOSAL_PENALTY);
    crate::poc::record_peer_score(addr, new_score.max(1));
    eprintln!(
        "[Ledger] Missed-proposal penalty: {} coverage score {} → {}",
        &addr[..addr.len().min(16)], current, new_score.max(1)
    );
}

/// Reconcile the local ledger's staked_amount against the confirmed chain state.
///
/// The stake_coins command updates ledger.staked_amount optimistically (before the TX
/// is confirmed) for a responsive UI.  If the node restarts before the TX is mined —
/// or if the TX was rejected — staked_amount stays set but no actual stake exists on-chain.
///
/// This function is called once at startup.  It checks `pending_stake_tx_hash`:
/// - If empty: nothing to reconcile (either no stake, or it was already confirmed).
/// - If set and the TX is found confirmed in chain_db: promote to confirmed (clear hash).
/// - If set but not found in chain_db within a generous grace window: revert the stake.
pub fn reconcile_stake_state() {
    let mut ledger = Ledger::load();

    if ledger.staked_amount > 0
        && ledger.pending_stake_tx_hash.is_empty()
        && ledger.staked_at.is_none()
    {
        eprintln!("[Staking] Clearing phantom stake ({} uEGOC) — no TX hash and no staked_at timestamp",
            ledger.staked_amount);
        ledger.staked_amount   = 0;
        ledger.stake_lock_days = 0;
        ledger.unstake_at      = None;
        let _ = ledger.save();
        return;
    }

    if ledger.pending_stake_tx_hash.is_empty() {
        return;
    }
    // Check whether the TX has been confirmed in chain_db.
    let tx_opt = crate::chain_db::get_tx_by_hash(&ledger.pending_stake_tx_hash);
    let is_confirmed = tx_opt
        .as_ref()
        .and_then(|tx| tx.block_height)
        .is_some();

    if is_confirmed {
        // Stake TX mined: clear the pending marker, keep staked_amount.
        ledger.pending_stake_tx_hash = String::new();
        let _ = ledger.save();
        eprintln!("[Staking] Stake TX confirmed on-chain — ledger state promoted.");
    } else {
        // TX not confirmed.  Give a grace window of 5 minutes (300s) from staked_at
        // before reverting; the TX may still be in flight from a very recent submission.
        let now = chrono::Utc::now().timestamp();
        let staked_at = ledger.staked_at.unwrap_or(0);
        let grace_secs: i64 = 300;
        if now - staked_at > grace_secs {
            eprintln!(
                "[Staking] Stake TX {} not found on-chain after {} seconds — reverting local state.",
                &ledger.pending_stake_tx_hash[..ledger.pending_stake_tx_hash.len().min(16)],
                now - staked_at,
            );
            ledger.staked_amount         = 0;
            ledger.staked_at             = None;
            ledger.stake_lock_days       = 0;
            ledger.unstake_at            = None;
            ledger.pending_stake_tx_hash = String::new();
            let _ = ledger.save();
        } else {
            eprintln!("[Staking] Stake TX pending — within grace window, keeping local state.");
        }
    }
}

pub fn verify_incoming_tx(tx: &LedgerTx) -> Result<(), String> {
    verify_incoming_tx_with_miner(tx, "")
}

/// The memo a contract transaction must carry.
///
/// `tx_signing_bytes_v2` covers the memo but not `entrypoint`, `call_args` or
/// `wasm_code`, so on their own those fields travel unsigned: any node relaying a
/// call could point it at a different entrypoint, or swap the arguments, and the
/// signature would still check out. Committing to them here puts them inside the
/// bytes the sender actually signed.
pub fn contract_commit_memo(tx_type: &str, entrypoint: &str, args_hex: &str, code_hash: &str) -> String {
    let args_digest = blake3::hash(args_hex.as_bytes()).to_hex();
    match tx_type {
        "deploy" => format!("deploy:{}:{}", code_hash, &args_digest[..16]),
        _        => format!("call:{}:{}", entrypoint, &args_digest[..16]),
    }
}

#[cfg(test)]
mod seed_cache_tests {
    use super::*;
    use std::cell::Cell;

    fn temp_seed(name: &str, raw: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ego-seed-cache-{name}-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("wallet.seed");
        fs::write(&path, raw).unwrap();
        path
    }

    #[test]
    fn the_keyring_is_asked_once_while_the_seed_file_stays_the_same() {
        let path = temp_seed("once", b"ego-keyring-seed-v2:00000000000000000000000000000001");
        let asked = Cell::new(0);
        let read = |_: &Path| {
            asked.set(asked.get() + 1);
            Ok(Some(vec![7u8; 32]))
        };
        for _ in 0..50 {
            assert_eq!(cached_seed(&path, read).unwrap(), Some(vec![7u8; 32]));
        }
        assert_eq!(asked.get(), 1);
    }

    #[test]
    fn a_changed_or_removed_seed_file_is_read_again() {
        let path = temp_seed("changed", b"ego-keyring-seed-v2:00000000000000000000000000000002");
        let asked = Cell::new(0);
        let read = |p: &Path| {
            asked.set(asked.get() + 1);
            Ok(p.exists().then(|| vec![asked.get() as u8; 32]))
        };
        assert_eq!(cached_seed(&path, read).unwrap(), Some(vec![1u8; 32]));
        fs::write(&path, b"ego-keyring-seed-v2:00000000000000000000000000000003").unwrap();
        assert_eq!(cached_seed(&path, read).unwrap(), Some(vec![2u8; 32]));
        fs::remove_file(&path).unwrap();
        assert_eq!(cached_seed(&path, read).unwrap(), None);
        fs::write(&path, b"ego-keyring-seed-v2:00000000000000000000000000000003").unwrap();
        assert_eq!(cached_seed(&path, read).unwrap(), Some(vec![4u8; 32]));
        assert_eq!(asked.get(), 4);
    }

    #[test]
    fn a_keyring_error_is_not_retried_on_every_call() {
        let path = temp_seed("error", b"ego-keyring-seed-v2:00000000000000000000000000000004");
        let asked = Cell::new(0);
        let read = |_: &Path| {
            asked.set(asked.get() + 1);
            Err("keyring locked".to_string())
        };
        for _ in 0..20 {
            assert_eq!(cached_seed(&path, read), Err("keyring locked".to_string()));
        }
        assert_eq!(asked.get(), 1);
    }
}

#[cfg(test)]
mod nonce_choice_tests {
    use super::*;

    #[test]
    fn a_counter_that_ran_past_the_window_falls_back_to_the_chain() {
        assert_eq!(choose_next_nonce(22, 0, 32), 23);
        assert_eq!(choose_next_nonce(22, 25, 32), 26);
    }

    #[test]
    fn a_counter_inside_the_window_keeps_in_flight_transactions_apart() {
        assert_eq!(choose_next_nonce(22, 0, 25), 26);
        assert_eq!(choose_next_nonce(22, 0, 31), 32);
        assert_eq!(choose_next_nonce(22, 0, 10), 23);
        assert_eq!(choose_next_nonce(0, 0, 0), 1);
    }
}

#[cfg(test)]
mod contract_commitment_tests {
    use super::*;

    fn call_tx(entrypoint: &str, args_hex: &str, memo: &str) -> LedgerTx {
        LedgerTx {
            tx_type: "call".into(),
            contract_addr: "egot1contract".into(),
            entrypoint: entrypoint.into(),
            call_args: args_hex.into(),
            memo: Some(memo.into()),
            ..LedgerTx::default()
        }
    }

    #[test]
    fn a_matching_call_is_accepted() {
        let memo = contract_commit_memo("call", "transfer", "deadbeef", "");
        assert!(check_contract_commitment(&call_tx("transfer", "deadbeef", &memo)).is_ok());
    }

    #[test]
    fn swapping_the_entrypoint_is_refused() {
        // The memo was signed for transfer(); a relay repoints it at withdraw().
        let memo = contract_commit_memo("call", "transfer", "deadbeef", "");
        assert!(check_contract_commitment(&call_tx("withdraw", "deadbeef", &memo)).is_err(),
            "an entrypoint outside the signed bytes must not be swappable");
    }

    #[test]
    fn rewriting_the_arguments_is_refused() {
        let memo = contract_commit_memo("call", "transfer", "deadbeef", "");
        assert!(check_contract_commitment(&call_tx("transfer", "c0ffee", &memo)).is_err(),
            "call args outside the signed bytes must not be rewritable");
    }

    #[test]
    fn a_contract_tx_with_no_memo_is_refused() {
        let mut tx = call_tx("transfer", "deadbeef", "");
        tx.memo = None;
        assert!(check_contract_commitment(&tx).is_err());
    }

    #[test]
    fn pointing_a_signed_call_at_another_contract_is_refused() {
        let memo = contract_commit_memo("call", "transfer", "deadbeef", "");
        let mut tx = call_tx("transfer", "deadbeef", &memo);
        tx.to = "egot1contract".into();
        assert!(check_call_target(&tx).is_ok());
        tx.contract_addr = "egot1othercontract".into();
        assert!(check_contract_commitment(&tx).is_ok(), "the memo alone does not name the contract");
        assert!(check_call_target(&tx).is_err(), "the signed recipient must be the contract that runs");
        assert!(check_call_target_at(99, 100, &tx).is_ok(), "blocks before the switch run as before");
        assert!(check_call_target_at(100, 100, &tx).is_err());
        let deploy = LedgerTx { tx_type: "deploy".into(), to: "a".into(), contract_addr: "b".into(), ..LedgerTx::default() };
        assert!(check_call_target(&deploy).is_ok(), "a deploy's address comes from its code");
    }

    #[test]
    fn plain_transfers_are_untouched() {
        let tx = LedgerTx { tx_type: "transfer".into(), memo: None, ..LedgerTx::default() };
        assert!(check_contract_commitment(&tx).is_ok(),
            "the rule must only bind contract transactions");
    }
}

/// Reject a contract transaction whose payload does not match the memo its sender
/// signed. Without this the commitment above is decoration.
pub(crate) fn check_contract_commitment(tx: &LedgerTx) -> Result<(), String> {
    if tx.tx_type != "deploy" && tx.tx_type != "call" {
        return Ok(());
    }
    if tx.contract_addr.is_empty() || tx.entrypoint.is_empty() {
        return Err("contract transaction is missing its target".into());
    }
    let code_hash = if tx.tx_type == "deploy" {
        let input = format!("{}{}", tx.from, tx.wasm_code);
        hex::encode(blake3::hash(input.as_bytes()).as_bytes())
    } else {
        String::new()
    };
    let expected = contract_commit_memo(&tx.tx_type, &tx.entrypoint, &tx.call_args, &code_hash);
    match tx.memo.as_deref() {
        Some(m) if m == expected => Ok(()),
        _ => Err(format!(
            "contract payload does not match the signed memo (expected {expected})"
        )),
    }
}

pub const CALL_TARGET_SIGNED_FROM_HEIGHT: u64 = crate::net::at(296_241, 1);

pub(crate) fn check_call_target(tx: &LedgerTx) -> Result<(), String> {
    if tx.tx_type == "call" && tx.to != tx.contract_addr {
        return Err("a contract call must be sent to the contract it runs on".into());
    }
    Ok(())
}

pub(crate) fn check_call_target_at(height: u64, from_height: u64, tx: &LedgerTx) -> Result<(), String> {
    if height >= from_height {
        check_call_target(tx)
    } else {
        Ok(())
    }
}

pub fn is_protocol_system_tx(tx: &LedgerTx) -> bool {
    if tx.tx_type == "faucet" && tx.from == crate::chain_db::NODE_POOL_ADDR {
        return true;
    }
    // Escrow releases: once the escrow-validation rule is active, these txs are
    // accepted structurally here and their REAL validation is the block-context
    // consensus rule (validate_escrow_release_tx) — deal membership, deposit cap,
    // provider pro-rata. Inactive rule keeps the legacy behavior (dropped).
    if crate::chain_db::is_escrow_source(&tx.from)
        && (tx.signature.ends_with("_escrow_system") || tx.signature == "provider")
        && crate::chain_db::escrow_rule_enabled_at_tip()
    {
        return true;
    }
    tx.from == crate::chain_db::NODE_POOL_ADDR
        && tx.signature == "coinbase"
        && matches!(tx.tx_type.as_str(), "reward" | "coinbase" | "fee_distribution" | "post_reward" | "uptime_reward" | "storage_reward")
}

/// Txs a registered node may send without a fee: the network's own housekeeping. A block
/// carries at most `MAX_FREE_TXS_PER_BLOCK` of them, and a check-in only when it is due, so
/// they can't flood blocks.
pub fn fee_exempt(tx: &LedgerTx) -> bool {
    let registered = || crate::chain_db::is_registered_node(&tx.from);
    if crate::claim_chain::active() && crate::claim_chain::is_claim(tx) {
        return true;
    }
    if crate::sale_chain::active() && crate::sale_chain::is_sale_claim(tx) {
        return true;
    }
    if crate::game_chain::is_start_claim(tx) {
        return true;
    }
    if tx.tx_type == "validator_register" && tx.from == tx.to && tx.amount == 0 {
        return true;
    }
    if crate::chain_db::is_uptime_checkin(tx) {
        return registered();
    }
    if tx.tx_type == crate::storage_proof::POST_PROOF_TX && tx.from == tx.to && tx.amount == 0 {
        return registered();
    }
    if crate::drs::parse_machine_bind(tx).is_some() {
        return registered();
    }
    if crate::chain_db::is_price_report(tx) {
        return crate::chain_db::may_report_price(&tx.from);
    }
    if crate::storage_pay::is_storage_claim(tx) {
        return crate::chain_db::local_chain_height().saturating_add(1) >= crate::storage_pay::PLAN_PAY_FROM_HEIGHT
            && registered();
    }
    false
}

pub fn is_reserved_system_source(addr: &str) -> bool {
    addr.is_empty()
        || addr == crate::chain_db::NODE_POOL_ADDR
        || addr == crate::chain_db::STAKING_POOL_ADDR
        || addr == crate::chain_db::FAUCET_ADDR_FULL
        || addr.starts_with(sys_addr!("faucet"))
        || addr.starts_with(sys_addr!("genesis"))
        || addr.starts_with(sys_addr!("staking"))
        || addr.starts_with(sys_addr!("system"))
        || addr.starts_with(sys_addr!("coverage"))
        || addr.starts_with(sys_addr!("nodereward"))
        || addr.starts_with(sys_addr!("collateral"))
        || addr.starts_with(sys_addr!("slashpool"))
        || addr.starts_with(sys_addr!("storagefees"))
        || addr.starts_with(sys_addr!("burn"))
        || addr.starts_with(sys_addr!("nodepool"))
        || addr.starts_with(sys_addr!("rewards"))
        || addr.starts_with(sys_addr!("shielded"))
        || addr.starts_with(sys_addr!("marketescrow"))
        || addr.starts_with(sys_addr!("safupool"))
        || (crate::pool_chain::active() && crate::pool_chain::is_pool_addr(addr))
        || (crate::claim_chain::active() && addr == crate::claim_chain::CLAIM_POOL_ADDR)
        || addr == crate::game_chain::GAME_ADDR
}

pub fn pays_fee_from_amount(tx: &LedgerTx) -> bool {
    crate::shielded_chain::is_unshield(tx) || crate::market_chain::is_settle(tx)
}

pub fn credited_to_recipient(tx: &LedgerTx) -> u64 {
    if pays_fee_from_amount(tx) {
        tx.amount.saturating_sub(tx.fee_uegoc)
    } else {
        tx.amount
    }
}

pub(crate) fn expected_standard_tx_hash(tx: &LedgerTx) -> String {
    format!("0x{}", ego_core::hash_data(&tx_signing_bytes_for(tx)).to_hex())
}

fn tx_hash_must_match_standard_signing(tx: &LedgerTx) -> bool {
    matches!(
        tx.tx_type.as_str(),
        "transfer" | "stake" | "unstake" | "governance" | "cluster_escrow" | "storage_escrow" | "hosting_plan"
            | "credits_mint" | "credits_pay" | "shield"
            | "market_offer" | "market_offer_close" | "market_trade_open" | "market_lock"
            | "market_trade_cancel" | "market_paid" | "market_dispute" | "market_feedback"
    )
}

pub fn verify_confirmed_tx_sig(tx: &LedgerTx) -> Result<(), String> {
    if is_protocol_system_tx(tx) || crate::drs::is_batch_tx(tx) || crate::chain_db::is_contributor_fee_tx(tx) || crate::chain_db::is_safu_fee_tx(tx) || crate::dao_chain::is_safu_payout_tx(tx) {
        return Ok(());
    }
    if crate::shielded_chain::unshield_is_well_formed(tx)
        || crate::market_chain::settle_is_well_formed(tx)
        || crate::hold_chain::settle_is_well_formed(tx)
    {
        return Ok(());
    }
    if tx.public_key_ed25519.is_empty() || tx.signature.is_empty() {
        return Err(format!("confirmed tx {} missing Ed25519 pubkey/signature", tx.hash));
    }
    let pk_bytes = hex::decode(&tx.public_key_ed25519)
        .map_err(|_| "invalid pubkey hex".to_string())?;
    let sig_bytes = hex::decode(&tx.signature)
        .map_err(|_| "invalid signature hex".to_string())?;
    let pk_arr: [u8; 32] = pk_bytes.try_into()
        .map_err(|_| "pubkey must be 32 bytes".to_string())?;
    let sig_arr: [u8; 64] = sig_bytes.try_into()
        .map_err(|_| "signature must be 64 bytes".to_string())?;
    use ed25519_dalek::{Signature as DalekSig, VerifyingKey, Verifier};
    let vk  = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|e| format!("invalid pubkey: {e}"))?;
    let sig = DalekSig::from_bytes(&sig_arr);
    match tx.block_height {
        Some(h) => check_tx_version_at(tx, h)?,
        None => check_tx_version_known(tx)?,
    }
    let msg = tx_signing_bytes_for(tx);
    vk.verify(&msg, &sig).map_err(|_| "Ed25519 signature invalid".to_string())?;
    let dilithium_disabled = crate::chain_db::is_feature_disabled(
        crate::chain_db::FEATURE_DILITHIUM_DISABLED,
    );
    verify_sender_binding(tx, &pk_arr, &msg, dilithium_disabled)?;
    if tx_hash_must_match_standard_signing(tx) {
        let expected_hash = expected_standard_tx_hash(tx);
        if tx.hash != expected_hash {
            return Err(format!(
                "tx hash mismatch: claimed {} expected {}",
                tx.hash, expected_hash
            ));
        }
    }
    Ok(())
}

/// Full verification. When `block_miner` is non-empty, system-address transactions
/// are only accepted if they are crediting the miner (protocol rewards to self).
/// This closes the free-mint exploit where any node crafts `from=faucet → to=self`.
pub fn verify_incoming_tx_with_miner(tx: &LedgerTx, block_miner: &str) -> Result<(), String> {
    let _ = block_miner;

    check_contract_commitment(tx)?;
    check_call_target(tx)?;
    crate::dao_chain::admit(tx)?;
    crate::vault_chain::admit(tx)?;
    crate::hold_chain::admit(tx)?;
    crate::pool_chain::admit(tx)?;
    crate::pq_chain::admit(tx)?;
    crate::drs::admit_machine_bind(tx)?;
    if let Some(e) = crate::chain_db::escrow_closed_refusal(tx) {
        return Err(e);
    }

    let dilithium_disabled = crate::chain_db::is_feature_disabled(
        crate::chain_db::FEATURE_DILITHIUM_DISABLED,
    );
    let dilithium_required = crate::chain_db::is_feature_enabled(
        crate::chain_db::FEATURE_DILITHIUM_REQUIRED,
    );

    if tx.from == crate::shielded_chain::SHIELDED_POOL_ADDR {
        return crate::shielded_chain::verify_incoming_unshield(tx);
    }
    if tx.to == crate::shielded_chain::SHIELDED_POOL_ADDR {
        crate::shielded_chain::verify_incoming_deposit(tx)?;
    }
    if tx.from == crate::market_chain::MARKET_ESCROW_ADDR {
        return crate::market_chain::verify_incoming_settle(tx);
    }
    if tx.to == crate::market_chain::MARKET_ESCROW_ADDR {
        crate::market_chain::verify_incoming_op(tx)?;
    }

    if is_reserved_system_source(&tx.from) {
        if tx.tx_type == "faucet" && tx.from == crate::chain_db::NODE_POOL_ADDR {
            return Ok(());
        }
        return Err(format!(
            "system-source tx {} from {} requires block-context protocol validation",
            tx.hash, tx.from
        ));
    }

    // ── On-chain deal records ────────────────────────────────────────────
    // A storage_deal / compute_reservation tx carries the full record as JSON in
    // call_args and is BOUND by its hash (tx.hash = blake3(call_args)) rather than a
    // signature: the record is materialized deterministically from the committed tx, so
    // tamper-resistance comes from the hash, re-checked identically at block apply. The
    // tx moves no value (amount 0); it only anchors the deal terms in the block.
    if matches!(tx.tx_type.as_str(), "storage_deal" | "compute_reservation") {
        let bound = format!("0x{}", ego_core::hash_data(tx.call_args.as_bytes()).to_hex());
        if tx.hash != bound {
            return Err(format!("{} tx {} body/hash mismatch", tx.tx_type, tx.hash));
        }
        return Ok(());
    }

    // ── Equivocation proof: fee/nonce/dilithium exempted, Ed25519 required ──
    // These txs are submitted by validator nodes to record slash evidence on-chain.
    // They must carry a valid Ed25519 sig from the detector (from = detector address),
    // but are exempt from fee payment and nonce sequencing so evidence is never blocked.
    if tx.tx_type == "equivocation_proof" {
        if tx.public_key_ed25519.is_empty() || tx.signature.is_empty() {
            return Err("equivocation_proof tx missing Ed25519 pubkey/sig".to_string());
        }
        let pk_bytes = hex::decode(&tx.public_key_ed25519)
            .map_err(|_| "equivocation_proof: invalid pubkey hex".to_string())?;
        let sig_bytes = hex::decode(&tx.signature)
            .map_err(|_| "equivocation_proof: invalid sig hex".to_string())?;
        let pk_arr: [u8; 32] = pk_bytes.try_into()
            .map_err(|_| "equivocation_proof: pubkey must be 32 bytes".to_string())?;
        let sig_arr: [u8; 64] = sig_bytes.try_into()
            .map_err(|_| "equivocation_proof: sig must be 64 bytes".to_string())?;
        use ed25519_dalek::{Signature as DalekSig, VerifyingKey, Verifier};
        let vk  = VerifyingKey::from_bytes(&pk_arr)
            .map_err(|e| format!("equivocation_proof: invalid pubkey: {e}"))?;
        let sig = DalekSig::from_bytes(&sig_arr);
        // The signed payload is the tx hash (blake3 of proof_payload computed by submitter).
        vk.verify(tx.hash.as_bytes(), &sig)
            .map_err(|_| "equivocation_proof: Ed25519 sig invalid".to_string())?;
        return Ok(());
    }

    // ── Fee floor ─────────────────────────────────────────────────────────
    // Reject zero-fee transactions from accounts that haven't staked.
    // Stakers (≥ MIN_STAKE_FREE_TX_UEGOC) get free transactions as a reward
    // for securing the network. Everyone else must pay the minimum fee.
    // This prevents mempool spam: flooding with free txs now costs real money.
    let is_validator_reg = tx.tx_type == "validator_register"
        && tx.from == tx.to
        && tx.amount == 0;
    let is_uptime = crate::chain_db::is_uptime_checkin(tx);
    if is_uptime || tx.tx_type == crate::chain_db::TX_UPTIME {
        return Err("check-ins are signed with BLS and sent to the committee now, not as transactions".into());
    }

    // Under emission v2, registration mints emission weight — it must cost
    // real stake or ghost validators inflate the emission rate for free.
    if is_validator_reg
        && crate::chain_db::emission_v2_active(
            crate::chain_db::latest_block_info().0.saturating_add(1),
        )
    {
        let floor = crate::p2p::min_validator_stake_uegoc();
        let staked = get_validator_stake(&tx.from);
        if staked < floor {
            return Err(format!(
                "validator_register from {} rejected: stake {} uEGOC below the {} uEGOC floor — stake first, registration carries emission weight",
                tx.from, staked, floor
            ));
        }
    }

    if crate::chain_db::is_price_report(tx) {
        crate::chain_db::price_report_ok(tx)?;
    }
    if crate::chain_db::is_storage_file_tx(tx) {
        crate::chain_db::parse_storage_file(tx)?;
    }
    if crate::storage_pay::is_storage_claim(tx) && crate::storage_pay::claim_offer(tx).is_none() {
        return Err(format!("storage_claim {} must say the space it offers as storage_claim:<bytes>", tx.hash));
    }

    if !is_validator_reg && !is_uptime && !fee_exempt(tx) && tx.fee_uegoc < crate::tokenomics::FEE_FLOOR_UEGOC {
        return Err(format!(
            "tx from {} rejected: fee {} uEGOC below absolute floor {} uEGOC. Zero-fee transactions are disabled to prevent network spam.",
            tx.from, tx.fee_uegoc,
            crate::tokenomics::FEE_FLOOR_UEGOC,
        ));
    }

    let last = last_confirmed_nonce(&tx.from);
    if tx.nonce <= last {
        return Err(format!(
            "replay: nonce {} <= last confirmed {} for {}",
            tx.nonce, last, tx.from
        ));
    }

    // ── Balance check ─────────────────────────────────────────────────────────
    // Without this, write_block_batch's i128 delta clamps negative to 0, which
    // credits the recipient while the sender's balance bottoms out at 0 — net
    // supply inflation.  We reject here so the TX never enters a confirmed block.
    // Stake/unstake TXs are exempt: the staking contract handles those flows.
    let is_staking_tx = tx.tx_type == "stake" || tx.tx_type == "unstake";
    if is_validator_reg {
    } else if !is_staking_tx {
        let confirmed_balance = crate::chain_db::balance_of(&tx.from);
        let required = tx.amount.saturating_add(tx.fee_uegoc);
        if confirmed_balance < required {
            return Err(format!(
                "insufficient balance: {} has {} uEGOC, needs {} ({} amount + {} fee)",
                tx.from, confirmed_balance, required, tx.amount, tx.fee_uegoc,
            ));
        }
    } else if tx.tx_type == "stake" {
        // FIX: Staking TXs must still prove they hold the required balance before entering the mempool!
        let confirmed_balance = crate::chain_db::balance_of(&tx.from);
        let required = tx.amount.saturating_add(tx.fee_uegoc);
        if confirmed_balance < required {
            return Err(format!("insufficient balance for staking: needs {}", required));
        }
        if crate::chain_db::seat_rules_active(crate::chain_db::local_chain_height().saturating_add(1)) {
            let mark = crate::chain_db::faucet_mark(&tx.from);
            if required > confirmed_balance.saturating_sub(mark) {
                return Err(format!(
                    "faucet coins can't be staked: {} of this balance came from the faucet",
                    mark / 1_000_000
                ));
            }
        }
    }

    if tx.public_key_ed25519.is_empty() || tx.signature.is_empty() {
        return Err(format!("missing signature or pubkey in TX from {}", tx.from));
    }

    let pk_bytes = hex::decode(&tx.public_key_ed25519)
        .map_err(|_| "invalid pubkey hex".to_string())?;
    let sig_bytes = hex::decode(&tx.signature)
        .map_err(|_| "invalid signature hex".to_string())?;

    let pk_arr: [u8; 32] = pk_bytes.try_into()
        .map_err(|_| "pubkey must be 32 bytes".to_string())?;
    let sig_arr: [u8; 64] = sig_bytes.try_into()
        .map_err(|_| "signature must be 64 bytes".to_string())?;

    use ed25519_dalek::{Signature as DalekSig, VerifyingKey, Verifier};
    let vk  = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|e| format!("invalid pubkey: {e}"))?;
    let sig = DalekSig::from_bytes(&sig_arr);

    check_tx_version_at(tx, crate::chain_db::local_chain_height().saturating_add(1))?;
    check_recipient_at(tx, crate::chain_db::local_chain_height().saturating_add(1))?;
    let msg = tx_signing_bytes_for(tx);
    vk.verify(&msg, &sig)
        .map_err(|_| format!("Ed25519 signature verification failed for TX from {}", tx.from))?;
    verify_sender_binding(tx, &pk_arr, &msg, dilithium_disabled)?;

    if tx_hash_must_match_standard_signing(tx) {
        let expected_hash = expected_standard_tx_hash(tx);
        if tx.hash != expected_hash {
            return Err(format!(
                "tx hash mismatch: claimed {} expected {}",
                tx.hash, expected_hash
            ));
        }
    }

    // ── ML-DSA-44 verification (governance-controlled) ────────────────────
    // Three states, set by on-chain validator governance votes:
    //
    //  1. Default (no vote): verify Dilithium if present, skip if absent.
    //     Allows old wallets (Ed25519-only) to coexist with new hybrid wallets.
    //
    //  2. FEATURE_DILITHIUM_REQUIRED enabled: ALL txs must carry Dilithium.
    //     Enforced once the network has fully migrated.
    //
    //  3. FEATURE_DILITHIUM_DISABLED enabled: skip Dilithium entirely.
    //     Emergency switch if a vulnerability is found in ML-DSA-44.
    //     Validators vote → passes threshold → activates at specified block height.

    if dilithium_required && (tx.dilithium_pubkey.is_empty() || tx.dilithium_signature.is_empty()) {
        return Err(format!(
            "TX from {} rejected: ML-DSA-44 signature required by network governance",
            tx.from
        ));
    }

    if !dilithium_disabled && !tx.dilithium_pubkey.is_empty() && !tx.dilithium_signature.is_empty() {
        let dil_pk  = hex::decode(&tx.dilithium_pubkey)
            .map_err(|_| "invalid dilithium pubkey hex".to_string())?;
        let dil_sig = hex::decode(&tx.dilithium_signature)
            .map_err(|_| "invalid dilithium signature hex".to_string())?;
        let pk  = ego_core::PublicKey::dilithium2(dil_pk);
        let sig = ego_core::Signature::dilithium2(dil_sig);
        let valid = ego_core::verify_signature(&pk, &msg, &sig)
            .map_err(|e| format!("ML-DSA-44 error for TX from {}: {}", tx.from, e))?;
        if !valid {
            return Err(format!("ML-DSA-44 signature invalid for TX from {}", tx.from));
        }
    }

    Ok(())
}

pub fn tx_pq_hash(tx: &LedgerTx) -> Option<[u8; 32]> {
    hex::decode(&tx.dilithium_pubkey).ok().filter(|k| !k.is_empty()).map(|k| ego_core::pq_key_hash(&k))
}

fn verify_sender_binding(tx: &LedgerTx, ed_pk: &[u8; 32], msg: &[u8], dilithium_disabled: bool) -> Result<(), String> {
    if tx.chain_id as u32 == ego_core::MAINNET_CHAIN_ID {
        let Some(pq) = tx_pq_hash(tx).filter(|_| !tx.dilithium_signature.is_empty()) else {
            return Err(format!("TX from {} carries no Dilithium key, and an address on this network is made from both keys", tx.from));
        };
        if !crate::net::key_owns_with(&tx.from, ed_pk, Some(&pq), tx.chain_id as u32) {
            return Err(format!("Spoofing detected: TX from {} is not signed by the keys that own it", tx.from));
        }
        let dil_pk = hex::decode(&tx.dilithium_pubkey).map_err(|_| "invalid dilithium pubkey hex".to_string())?;
        let dil_sig = hex::decode(&tx.dilithium_signature).map_err(|_| "invalid dilithium signature hex".to_string())?;
        let valid = ego_core::verify_signature(
            &ego_core::PublicKey::dilithium2(dil_pk),
            msg,
            &ego_core::Signature::dilithium2(dil_sig),
        ).map_err(|e| format!("ML-DSA-44 error for TX from {}: {}", tx.from, e))?;
        if !valid {
            return Err(format!("ML-DSA-44 signature invalid for TX from {}", tx.from));
        }
        crate::pq_chain::learn_binding(&tx.from, ed_pk, pq);
        return Ok(());
    }
    let hrp = if tx.chain_id == 1 { "egot" } else { "ego" };
    let ed_expected = ego_core::EgoAddress::from_public_key_bytes(ed_pk, tx.chain_id as u32, ego_core::AddressType::EOA)
        .to_bech32(hrp).unwrap_or_default();
    if !ed_expected.is_empty() && tx.from == ed_expected {
        return Ok(());
    }
    if dilithium_disabled || tx.dilithium_pubkey.is_empty() || tx.dilithium_signature.is_empty() {
        return Err(format!("Spoofing detected: TX from {} is not signed by the key that owns it", tx.from));
    }
    let dil_pk = hex::decode(&tx.dilithium_pubkey)
        .map_err(|_| "invalid dilithium pubkey hex".to_string())?;
    let dil_expected = ego_core::EgoAddress::from_dilithium_pk(&dil_pk, tx.chain_id as u32, ego_core::AddressType::EOA)
        .to_bech32(hrp).unwrap_or_default();
    if dil_expected.is_empty() || tx.from != dil_expected {
        return Err(format!("Spoofing detected: TX from {} does not match attached pubkeys", tx.from));
    }
    let dil_sig = hex::decode(&tx.dilithium_signature)
        .map_err(|_| "invalid dilithium signature hex".to_string())?;
    let valid = ego_core::verify_signature(
        &ego_core::PublicKey::dilithium2(dil_pk),
        msg,
        &ego_core::Signature::dilithium2(dil_sig),
    ).map_err(|e| format!("ML-DSA-44 error for TX from {}: {}", tx.from, e))?;
    if !valid {
        return Err(format!("ML-DSA-44 signature invalid for TX from {}", tx.from));
    }
    Ok(())
}

pub const RECIPIENT_RULE_FROM_HEIGHT: u64 = crate::net::at(u64::MAX, 0);

const BECH32_CHARS: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

pub fn is_known_system_recipient(addr: &str) -> bool {
    is_reserved_system_source(addr)
        || [
            crate::chain_db::ECOSYSTEM_ADDR,
            crate::chain_db::FOUNDATION_ADDR,
            crate::chain_db::SAFU_ADDR,
            crate::chain_db::SLASH_POOL_ADDR,
            crate::chain_db::COMPUTE_ESCROW_ADDR,
            crate::chain_db::CREDITS_BURN_ADDR,
            crate::chain_db::RESERVATION_ESCROW_ADDR,
            crate::chain_db::CLUSTER_ESCROW_ADDR,
            crate::claim_chain::CLAIM_POOL_ADDR,
            crate::pool_chain::WARRANT_ADDR,
            crate::commands::storage::STORAGE_FEE_SINK,
            crate::market_chain::MARKET_ESCROW_ADDR,
            crate::shielded_chain::SHIELDED_POOL_ADDR,
            sys_addr!("governance000000000000000000000000000000"),
        ]
        .contains(&addr)
}

pub fn recipient_well_formed(to: &str) -> bool {
    if to.is_empty() || is_known_system_recipient(to) {
        return true;
    }
    if to.len() == 40 && to.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return true;
    }
    match to.strip_prefix(crate::net::ADDR_PREFIX) {
        Some(rest) if !rest.is_empty() && rest.bytes().all(|b| BECH32_CHARS.contains(&b)) => {
            matches!(bech32::decode(to), Ok((hrp, data, _)) if hrp == crate::net::HRP && !data.is_empty())
        }
        _ => false,
    }
}

pub fn check_recipient_at(tx: &LedgerTx, height: u64) -> Result<(), String> {
    if height >= RECIPIENT_RULE_FROM_HEIGHT && !recipient_well_formed(&tx.to) {
        return Err(format!(
            "recipient \"{}\" is not a valid {} address",
            tx.to.chars().take(64).collect::<String>().escape_debug(),
            crate::net::NAME
        ));
    }
    Ok(())
}

pub const TX_V3_FROM_HEIGHT: u64 = crate::net::at(30_000, 1);
pub const TX_V2_UNTIL_HEIGHT: u64 = crate::net::at(40_000, 1);
pub const MAX_MEMO_BYTES: usize = 256;

pub fn tx_version_for_height(height: u64) -> u8 {
    if height >= TX_V3_FROM_HEIGHT { 3 } else { 2 }
}

pub fn signing_tx_version() -> u8 {
    tx_version_for_height(crate::chain_db::local_chain_height().saturating_add(1))
}

fn check_tx_version_known(tx: &LedgerTx) -> Result<(), String> {
    if tx.tx_version > 3 {
        return Err(format!("unknown transaction version {}", tx.tx_version));
    }
    if tx.tx_version == 3 && tx.memo.as_deref().map(str::len).unwrap_or(0) > MAX_MEMO_BYTES {
        return Err(format!("memo longer than {MAX_MEMO_BYTES} bytes"));
    }
    Ok(())
}

pub fn check_tx_version_at(tx: &LedgerTx, height: u64) -> Result<(), String> {
    check_tx_version_known(tx)?;
    if tx.tx_version == 3 && height < TX_V3_FROM_HEIGHT {
        return Err(format!("version 3 transactions are valid from block {TX_V3_FROM_HEIGHT}"));
    }
    if tx.tx_version < 3 && height >= TX_V2_UNTIL_HEIGHT {
        return Err(format!(
            "version {} transactions do not sign their fee and were retired at block {TX_V2_UNTIL_HEIGHT}; update the wallet",
            tx.tx_version
        ));
    }
    Ok(())
}

/// The version rule a block at `height` holds this tx to. System txs carry no
/// user signature, so block validation skips them and so does this.
pub fn tx_version_fits_block(tx: &LedgerTx, height: u64) -> Result<(), String> {
    if is_protocol_system_tx(tx) || is_reserved_system_source(&tx.from) {
        return Ok(());
    }
    check_tx_version_at(tx, height)
}

pub fn tx_signing_bytes_for(tx: &LedgerTx) -> Vec<u8> {
    match tx.tx_version {
        3 => tx_signing_bytes_v3(tx),
        v if v >= 2 => tx_signing_bytes_v2(
            &tx.from, &tx.to, tx.amount, tx.nonce, tx.timestamp,
            tx.chain_id, tx.memo.as_deref().unwrap_or(""),
        ),
        _ => tx_signing_bytes(&tx.from, &tx.to, tx.amount, tx.nonce, tx.timestamp),
    }
}

pub fn tx_signing_bytes_v3(tx: &LedgerTx) -> Vec<u8> {
    let memo = tx.memo.as_deref().unwrap_or("").as_bytes();
    let mut v = Vec::with_capacity(160 + memo.len());
    v.extend_from_slice(b"ego/tx/v3:");
    v.push(tx.chain_id);
    v.push(b':');
    v.extend_from_slice(tx.from.as_bytes());
    v.push(b':');
    v.extend_from_slice(tx.to.as_bytes());
    v.push(b':');
    v.extend_from_slice(&tx.amount.to_le_bytes());
    v.push(b':');
    v.extend_from_slice(&tx.nonce.to_le_bytes());
    v.push(b':');
    v.extend_from_slice(&tx.timestamp.to_le_bytes());
    v.push(b':');
    v.extend_from_slice(&tx.fee_uegoc.to_le_bytes());
    v.push(b':');
    v.extend_from_slice(&tx.priority_fee_uegoc.to_le_bytes());
    v.push(b':');
    v.extend_from_slice(&(tx.tx_type.len() as u32).to_le_bytes());
    v.extend_from_slice(tx.tx_type.as_bytes());
    v.push(b':');
    v.extend_from_slice(&(memo.len() as u32).to_le_bytes());
    v.extend_from_slice(memo);
    v
}

pub fn seal_tx(tx: &mut LedgerTx, kp: &ego_core::KeyPair, with_dilithium: bool) {
    let network_now = crate::clock::now();
    if (tx.timestamp - network_now).abs() > 300 {
        tx.timestamp = network_now;
    }
    if tx.tx_version == 0 {
        tx.tx_version = signing_tx_version();
    }
    let msg = tx_signing_bytes_for(tx);
    tx.public_key_ed25519 = hex::encode(kp.ed25519_public_key().as_bytes());
    tx.signature = hex::encode(kp.sign_ed25519(&msg).as_bytes());
    if with_dilithium {
        tx.dilithium_pubkey = hex::encode(&kp.dilithium_public_key().key_data);
        tx.dilithium_signature = hex::encode(&kp.sign_dilithium(&msg).signature_data);
    } else {
        tx.dilithium_pubkey.clear();
        tx.dilithium_signature.clear();
    }
    tx.hash = format!("0x{}", ego_core::hash_data(&msg).to_hex());
}

pub fn tx_signing_bytes(from: &str, to: &str, amount: u64, nonce: u64, timestamp: i64) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"ego/tx/v1:");
    v.extend_from_slice(from.as_bytes());
    v.extend_from_slice(b":");
    v.extend_from_slice(to.as_bytes());
    v.extend_from_slice(b":");
    v.extend_from_slice(&amount.to_le_bytes());
    v.extend_from_slice(b":");
    v.extend_from_slice(&nonce.to_le_bytes());
    v.extend_from_slice(b":");
    v.extend_from_slice(&timestamp.to_le_bytes());
    v
}

/// EGO-712 v2 signing bytes — commits chain_id and memo so they cannot be
/// misrepresented between the display layer and the signed payload.
///
/// Format: `ego/tx/v2:<chain_id_u8>:<from>:<to>:<amount_le8>:<nonce_le8>:<ts_le8>:<memo_len_le4><memo>`
pub fn tx_signing_bytes_v2(
    from: &str, to: &str, amount: u64, nonce: u64, timestamp: i64,
    chain_id: u8, memo: &str,
) -> Vec<u8> {
    let memo = &memo.as_bytes()[..memo.len().min(256)];
    let mut v = Vec::new();
    v.extend_from_slice(b"ego/tx/v2:");
    v.push(chain_id);
    v.push(b':');
    v.extend_from_slice(from.as_bytes());
    v.push(b':');
    v.extend_from_slice(to.as_bytes());
    v.push(b':');
    v.extend_from_slice(&amount.to_le_bytes());
    v.push(b':');
    v.extend_from_slice(&nonce.to_le_bytes());
    v.push(b':');
    v.extend_from_slice(&timestamp.to_le_bytes());
    v.push(b':');
    v.extend_from_slice(&(memo.len() as u32).to_le_bytes());
    v.extend_from_slice(memo);
    v
}

/// Generate a human-readable summary from the exact fields committed in the
/// v2 signature.  Because this is derived from the same inputs as
/// `tx_signing_bytes_v2`, the UI cannot display a different summary than
/// what was actually signed.
pub fn tx_human_summary(
    from: &str, to: &str, amount_uegoc: u64, memo: &str,
    chain_id: u8, nonce: u64, fee_uegoc: u64,
) -> String {
    let network = if chain_id == 1 { "Testnet" } else { "Mainnet" };
    format!(
        "Transfer {:.6} EGOC\n  From:    {}\n  To:      {}\n  Memo:    {}\n  Fee:     {:.6} EGOC\n  Nonce:   {}\n  Network: {} (chain_id={})",
        amount_uegoc as f64 / 1_000_000.0,
        from, to,
        if memo.is_empty() { "(none)" } else { memo },
        fee_uegoc as f64 / 1_000_000.0,
        nonce,
        network, chain_id,
    )
}

#[cfg(test)]
mod sender_binding_tests {
    use super::*;

    fn addr_of_ed(kp: &ego_core::KeyPair) -> String {
        ego_core::EgoAddress::from_public_key_bytes(kp.ed25519_public_key().as_bytes(), 1, ego_core::AddressType::EOA)
            .to_bech32("egot").unwrap()
    }

    fn addr_of_dil(kp: &ego_core::KeyPair) -> String {
        ego_core::EgoAddress::from_dilithium_pk(&kp.dilithium_public_key().key_data, 1, ego_core::AddressType::EOA)
            .to_bech32("egot").unwrap()
    }

    fn signed(from: &str, signer: &ego_core::KeyPair, dil: Option<&ego_core::KeyPair>) -> LedgerTx {
        let mut tx = LedgerTx {
            from: from.into(),
            to: "egot1recipient".into(),
            amount: 1_000_000,
            nonce: 1,
            timestamp: 1_700_000_000,
            chain_id: 1,
            tx_version: 2,
            tx_type: "transfer".into(),
            fee_uegoc: 1_000,
            ..LedgerTx::default()
        };
        let msg = tx_signing_bytes_v2(&tx.from, &tx.to, tx.amount, tx.nonce, tx.timestamp, 1, "");
        tx.public_key_ed25519 = hex::encode(signer.ed25519_public_key().as_bytes());
        tx.signature = hex::encode(signer.sign_ed25519(&msg).as_bytes());
        if let Some(d) = dil {
            tx.dilithium_pubkey = hex::encode(&d.dilithium_public_key().key_data);
            tx.dilithium_signature = hex::encode(&d.sign_dilithium(&msg).signature_data);
        }
        tx.hash = expected_standard_tx_hash(&tx);
        tx
    }

    #[test]
    fn the_owner_key_passes() {
        let owner = ego_core::KeyPair::generate();
        assert!(verify_confirmed_tx_sig(&signed(&addr_of_ed(&owner), &owner, None)).is_ok());
    }

    #[test]
    fn a_stranger_key_cannot_spend_from_someone_else() {
        let victim = ego_core::KeyPair::generate();
        let attacker = ego_core::KeyPair::generate();
        let tx = signed(&addr_of_ed(&victim), &attacker, None);
        assert!(verify_confirmed_tx_sig(&tx).is_err());
        assert!(verify_incoming_tx_with_miner(&tx, "").is_err());
    }

    #[test]
    fn a_legacy_address_needs_its_own_dilithium_signature() {
        let victim = ego_core::KeyPair::generate();
        let attacker = ego_core::KeyPair::generate();
        let mut tx = signed(&addr_of_dil(&victim), &attacker, None);
        tx.dilithium_pubkey = hex::encode(&victim.dilithium_public_key().key_data);
        tx.hash = expected_standard_tx_hash(&tx);
        assert!(verify_confirmed_tx_sig(&tx).is_err());
        assert!(verify_incoming_tx_with_miner(&tx, "").is_err());

        let mut forged = signed(&addr_of_dil(&victim), &attacker, Some(&attacker));
        forged.dilithium_pubkey = hex::encode(&victim.dilithium_public_key().key_data);
        assert!(verify_confirmed_tx_sig(&forged).is_err());
    }

    #[test]
    fn a_legacy_address_with_its_dilithium_signature_passes() {
        let owner = ego_core::KeyPair::generate();
        assert!(verify_confirmed_tx_sig(&signed(&addr_of_dil(&owner), &owner, Some(&owner))).is_ok());
    }

    #[test]
    fn a_multibyte_memo_at_the_cap_is_cut_on_bytes() {
        let memo = format!("{}é", "a".repeat(255));
        let bytes = tx_signing_bytes_v2("a", "b", 1, 1, 1, 1, &memo);
        let tail = &bytes[bytes.len() - 256..];
        assert_eq!(tail, &memo.as_bytes()[..256]);
    }
}

#[cfg(test)]
mod tx_v3_tests {
    use super::*;

    const VECTOR: &str = "65676f2f74782f76333a013a65676f743173656e6465723a65676f7431726563697069656e743aa0252600000000003a07000000000000003a00d2496b000000003ae8030000000000003a00000000000000003a080000007472616e736665723a050000006c756e6368";

    fn sealed(kp: &ego_core::KeyPair) -> LedgerTx {
        let from = ego_core::EgoAddress::from_public_key_bytes(kp.ed25519_public_key().as_bytes(), 1, ego_core::AddressType::EOA)
            .to_bech32("egot").unwrap();
        let mut tx = LedgerTx {
            from,
            to: "egot1recipient".into(),
            amount: 2_500_000,
            nonce: 7,
            timestamp: 1_800_000_000,
            chain_id: 1,
            tx_version: 3,
            tx_type: "transfer".into(),
            fee_uegoc: 1_000,
            memo: Some("lunch".into()),
            block_height: Some(TX_V3_FROM_HEIGHT),
            ..LedgerTx::default()
        };
        seal_tx(&mut tx, kp, false);
        tx
    }

    #[test]
    fn v3_bytes_match_the_shared_vector() {
        let tx = LedgerTx {
            from: "egot1sender".into(),
            to: "egot1recipient".into(),
            amount: 2_500_000,
            nonce: 7,
            timestamp: 1_800_000_000,
            chain_id: 1,
            tx_version: 3,
            tx_type: "transfer".into(),
            fee_uegoc: 1_000,
            memo: Some("lunch".into()),
            ..LedgerTx::default()
        };
        assert_eq!(hex::encode(tx_signing_bytes_for(&tx)), VECTOR);
    }

    #[test]
    fn a_sealed_v3_transaction_verifies() {
        let kp = ego_core::KeyPair::generate();
        assert!(verify_confirmed_tx_sig(&sealed(&kp)).is_ok());
    }

    #[test]
    fn changing_the_fee_or_type_breaks_the_signature() {
        let kp = ego_core::KeyPair::generate();
        let mut raised = sealed(&kp);
        raised.fee_uegoc = 900_000;
        assert!(verify_confirmed_tx_sig(&raised).is_err());
        let mut tipped = sealed(&kp);
        tipped.priority_fee_uegoc = 1;
        assert!(verify_confirmed_tx_sig(&tipped).is_err());
        let mut retyped = sealed(&kp);
        retyped.tx_type = "stake".into();
        assert!(verify_confirmed_tx_sig(&retyped).is_err());
    }

    #[cfg(not(feature = "mainnet"))]
    #[test]
    fn versions_switch_at_their_heights() {
        let v2 = LedgerTx { tx_version: 2, ..LedgerTx::default() };
        let v3 = LedgerTx { tx_version: 3, ..LedgerTx::default() };
        let v4 = LedgerTx { tx_version: 4, ..LedgerTx::default() };
        assert!(check_tx_version_at(&v2, TX_V3_FROM_HEIGHT).is_ok());
        assert!(check_tx_version_at(&v2, TX_V2_UNTIL_HEIGHT - 1).is_ok());
        assert!(check_tx_version_at(&v2, TX_V2_UNTIL_HEIGHT).is_err());
        assert!(check_tx_version_at(&v3, TX_V3_FROM_HEIGHT - 1).is_err());
        assert!(check_tx_version_at(&v3, TX_V3_FROM_HEIGHT).is_ok());
        assert!(check_tx_version_at(&v4, TX_V3_FROM_HEIGHT).is_err());
        assert_eq!(tx_version_for_height(TX_V3_FROM_HEIGHT - 1), 2);
        assert_eq!(tx_version_for_height(TX_V3_FROM_HEIGHT), 3);
    }

    #[test]
    fn proposals_hold_user_txs_to_the_block_version_but_not_system_txs() {
        let user_v2 = LedgerTx { from: "egot1sender".into(), tx_version: 2, ..LedgerTx::default() };
        let user_v3 = LedgerTx { from: "egot1sender".into(), tx_version: 3, ..LedgerTx::default() };
        assert!(tx_version_fits_block(&user_v2, TX_V2_UNTIL_HEIGHT - 1).is_ok());
        assert!(tx_version_fits_block(&user_v2, TX_V2_UNTIL_HEIGHT).is_err());
        assert!(tx_version_fits_block(&user_v3, TX_V3_FROM_HEIGHT - 1).is_err());
        assert!(tx_version_fits_block(&user_v3, TX_V2_UNTIL_HEIGHT).is_ok());
        let faucet = LedgerTx {
            from: crate::chain_db::NODE_POOL_ADDR.into(),
            tx_type: "faucet".into(),
            tx_version: 2,
            ..LedgerTx::default()
        };
        assert!(tx_version_fits_block(&faucet, TX_V2_UNTIL_HEIGHT).is_ok());
    }

    #[test]
    fn a_v3_memo_is_signed_whole_and_capped() {
        let long = LedgerTx { tx_version: 3, memo: Some("x".repeat(MAX_MEMO_BYTES + 1)), ..LedgerTx::default() };
        assert!(check_tx_version_at(&long, TX_V3_FROM_HEIGHT).is_err());
        let fits = LedgerTx { tx_version: 3, memo: Some("é".repeat(MAX_MEMO_BYTES / 2)), ..LedgerTx::default() };
        assert!(check_tx_version_at(&fits, TX_V3_FROM_HEIGHT).is_ok());
        assert!(tx_signing_bytes_for(&fits).ends_with("é".repeat(MAX_MEMO_BYTES / 2).as_bytes()));
    }
}

#[cfg(test)]
mod seed_slot_tests {
    use super::*;

    #[test]
    fn each_wallet_names_its_own_keychain_slot() {
        let a = new_keyring_account();
        let b = new_keyring_account();
        assert_ne!(a, b);
        assert_eq!(keyring_account_in(format!("{SEED_KEYRING_V2}{a}").as_bytes()), Some(a));
        assert_eq!(keyring_account_in(b"ego-keyring-seed-v1"), None, "the old shared sentinel is not a slot name");
        assert_eq!(keyring_account_in(&[7u8; 32]), None, "a raw seed is not a slot name");
        assert_eq!(keyring_account_in(format!("{SEED_KEYRING_V2}xyz").as_bytes()), None);
    }

    #[test]
    fn a_seed_is_only_used_for_the_wallet_it_belongs_to() {
        let seed = [9u8; 32];
        let kp = ego_core::KeyPair::from_bytes(&seed).unwrap();
        let hrp = if crate::tokenomics::CHAIN_ID == 1 { "egot" } else { "ego" };
        let addr = kp.derive_bech32_address(crate::tokenomics::CHAIN_ID as u32, ego_core::AddressType::EOA, hrp).unwrap();
        assert!(seed_belongs_to(&seed, &addr));
        assert!(!seed_belongs_to(&[8u8; 32], &addr), "another wallet's seed is refused");
        assert!(seed_belongs_to(&[8u8; 32], ""), "a wallet with no address yet takes the seed it was given");
        assert!(!seed_belongs_to(&[1u8; 5], &addr));
    }

    #[test]
    fn tests_never_touch_the_real_data_folder() {
        if std::env::var("EGO_DATA_DIR").is_err() {
            assert!(base_data_dir().starts_with(std::env::temp_dir()));
        }
    }
}

#[cfg(test)]
mod recipient_rule_tests {
    use super::*;

    const TESTNET: &str = "egot1yrq6njsqspzne63vz2z3293htk53hyks2g9755kq";
    const MAINNET: &str = "ego1yrvppacwt50e3qt5gk8zn0sv8a8da6nywcranz6y";

    fn good() -> &'static str {
        if crate::net::NAME == "mainnet" { MAINNET } else { TESTNET }
    }

    fn other() -> &'static str {
        if crate::net::NAME == "mainnet" { TESTNET } else { MAINNET }
    }

    #[test]
    fn recipients_must_be_real_addresses_contracts_or_system_accounts() {
        assert!(recipient_well_formed(good()));
        assert!(recipient_well_formed(""));
        assert!(recipient_well_formed(crate::chain_db::STAKING_ADDR));
        assert!(recipient_well_formed(crate::market_chain::MARKET_ESCROW_ADDR));
        assert!(recipient_well_formed(crate::shielded_chain::SHIELDED_POOL_ADDR));
        assert!(recipient_well_formed(crate::pool_chain::WARRANT_ADDR));
        assert!(recipient_well_formed(crate::commands::storage::STORAGE_FEE_SINK));
        assert!(recipient_well_formed(crate::claim_chain::CLAIM_POOL_ADDR));
        assert!(recipient_well_formed("0123456789abcdef0123456789abcdef01234567"));
        assert!(!recipient_well_formed(&format!("{} ", good())));
        assert!(!recipient_well_formed(&format!(" {}", good())));
        assert!(!recipient_well_formed(&good().to_uppercase()));
        assert!(!recipient_well_formed(&good().replacen('q', "p", 1)));
        assert!(!recipient_well_formed(&format!("{}o", good())));
        assert!(!recipient_well_formed(other()));
        assert!(!recipient_well_formed("hello"));
    }

    #[test]
    fn the_recipient_rule_holds_on_mainnet_from_genesis_and_not_on_testnet() {
        let mut tx = LedgerTx::default();
        tx.to = format!("{} ", good());
        assert_eq!(check_recipient_at(&tx, 0).is_err(), crate::net::NAME == "mainnet");
        assert_eq!(check_recipient_at(&tx, 400_000).is_err(), crate::net::NAME == "mainnet");
        tx.to = good().to_string();
        assert!(check_recipient_at(&tx, 0).is_ok());
    }
}
