use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tempfile::Builder;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

const MAGIC: &[u8; 8] = b"LOCKNOTE";
const VERSION: u8 = 1;
const HEADER: usize = 8 + 1 + 16 + 24;
const TAG: usize = 16;
const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
const MAX_FILE: usize = HEADER + MAX_PAYLOAD + TAG;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notes {
    pub notes: Vec<Note>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub id: Uuid,
    pub title: String,
    pub body: String,
    pub created_at: u64,
    pub updated_at: u64,
}

impl Note {
    pub fn new() -> Self {
        let now = unix_seconds();
        Self {
            id: Uuid::new_v4(),
            title: String::new(),
            body: String::new(),
            created_at: now,
            updated_at: now,
        }
    }

    pub fn label(&self) -> &str {
        if self.title.trim().is_empty() {
            "Untitled"
        } else {
            self.title.trim()
        }
    }
}

impl Default for Note {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Note {
    fn drop(&mut self) {
        self.title.zeroize();
        self.body.zeroize();
    }
}

pub fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub struct Vault {
    path: PathBuf,
    writer_lock: File,
    salt: [u8; 16],
    key: Zeroizing<[u8; 32]>,
}

impl Vault {
    pub fn create(path: &Path, passphrase: &str) -> Result<Self> {
        ensure!(!passphrase.is_empty(), "Enter a passphrase.");
        let (path, lock) = lock_writer(path)?;
        let mut salt = [0; 16];
        getrandom::fill(&mut salt)
            .map_err(|error| anyhow!("Operating system randomness unavailable: {error}"))?;
        let vault = Self {
            path,
            writer_lock: lock,
            salt,
            key: derive(passphrase, &salt)?,
        };
        write_file(&vault.path, &vault.snapshot(&Notes::default())?, false)?;
        Ok(vault)
    }

    pub fn open(path: &Path, passphrase: &str) -> Result<(Self, Notes)> {
        let (path, lock) = lock_writer(path)?;
        let bytes = read_snapshot(&path)?;
        let salt = header_salt(&bytes)?;
        let key = derive(passphrase, &salt)?;
        let notes = decode(&bytes, &key)?;
        Ok((
            Self {
                path,
                writer_lock: lock,
                salt,
                key,
            },
            notes,
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn id(&self) -> Uuid {
        Uuid::from_bytes(self.salt)
    }

    pub fn prepare_save(&self, notes: &Notes) -> Result<PendingSave> {
        Ok(PendingSave {
            path: self.path.clone(),
            bytes: self.snapshot(notes)?,
            _writer_lock: self
                .writer_lock
                .try_clone()
                .context("Could not retain the vault lock for saving")?,
        })
    }

    fn snapshot(&self, notes: &Notes) -> Result<Vec<u8>> {
        let mut payload = Zeroizing::new(Vec::new());
        serde_json::to_writer(&mut *payload, notes).context("Could not encode notes")?;
        ensure!(
            payload.len() <= MAX_PAYLOAD,
            "Vault exceeds the 16 MiB note limit."
        );

        let mut nonce = [0; 24];
        getrandom::fill(&mut nonce)
            .map_err(|error| anyhow!("Operating system randomness unavailable: {error}"))?;
        let mut header = Vec::with_capacity(HEADER + payload.len() + TAG);
        header.extend_from_slice(MAGIC);
        header.push(VERSION);
        header.extend_from_slice(&self.salt);
        header.extend_from_slice(&nonce);
        let cipher = XChaCha20Poly1305::new((&*self.key).into());
        let tag = cipher
            .encrypt_in_place_detached(XNonce::from_slice(&nonce), &header, &mut payload)
            .map_err(|_| anyhow!("Could not encrypt notes."))?;
        header.extend_from_slice(&payload);
        header.extend_from_slice(&tag);
        Ok(header)
    }

    pub fn check_passphrase(&self, passphrase: &str) -> Result<()> {
        let candidate = derive(passphrase, &self.salt)?;
        ensure!(
            bool::from(self.key.as_slice().ct_eq(candidate.as_slice())),
            "Incorrect passphrase."
        );
        Ok(())
    }

    pub fn backup(&self, destination: &Path) -> Result<()> {
        let destination = backup_path(destination)?;
        let bytes = read_snapshot(&self.path)?;
        decode(&bytes, &self.key)?;
        write_file(&destination, &bytes, false)
    }

    pub fn restore(path: &Path, source: &Path, passphrase: &str) -> Result<(Self, Notes)> {
        let (path, lock) = lock_writer(path)?;
        let bytes = read_snapshot(source)?;
        let salt = header_salt(&bytes)?;
        let key = derive(passphrase, &salt)?;
        let notes = decode(&bytes, &key)?;
        write_file(&path, &bytes, false)?;
        Ok((
            Self {
                path,
                writer_lock: lock,
                salt,
                key,
            },
            notes,
        ))
    }
}

pub struct PendingSave {
    path: PathBuf,
    bytes: Vec<u8>,
    _writer_lock: File,
}

impl PendingSave {
    pub fn commit(self) -> Result<()> {
        write_file(&self.path, &self.bytes, true)
    }
}

pub fn recover(path: &Path, passphrase: &str) -> Result<Notes> {
    let bytes = read_snapshot(path)?;
    let key = derive(passphrase, &header_salt(&bytes)?)?;
    decode(&bytes, &key)
}

pub fn vault_id(path: &Path) -> Result<Uuid> {
    Ok(Uuid::from_bytes(header_salt(&read_snapshot(path)?)?))
}

/// Copies the committed vault file without decrypting it or taking the writer lock.
pub fn backup_locked(source: &Path, destination: &Path) -> Result<()> {
    let destination = backup_path(destination)?;
    let bytes = read_snapshot(source)?;
    write_file(&destination, &bytes, false)
}

pub fn default_vault_path() -> Result<PathBuf> {
    let base =
        BaseDirs::new().context("The operating system did not provide a local data folder.")?;
    let folder = resolve_folder(&base.data_local_dir().join("locknote"))?;
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&folder)
        .context("Could not create the Locknote data folder")?;
    Ok(folder.join("vault.locknote"))
}

pub fn load_auto_lock(vault: &Path) -> u64 {
    let path = vault.with_file_name("vault.locknote.settings");
    if !path
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
    {
        return 5;
    }
    File::open(path)
        .ok()
        .and_then(|file| {
            let mut value = String::new();
            file.take(4).read_to_string(&mut value).ok()?;
            value
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|value| [1, 5, 15, 30].contains(value))
        })
        .unwrap_or(5)
}

pub fn save_auto_lock(vault: &Path, minutes: u64) -> Result<()> {
    ensure!(
        [1, 5, 15, 30].contains(&minutes),
        "Invalid auto-lock timeout."
    );
    let path = checked_path(&vault.with_file_name("vault.locknote.settings"))?;
    write_file(&path, minutes.to_string().as_bytes(), true)
        .context("Could not save the auto-lock setting")
}

fn derive(passphrase: &str, salt: &[u8; 16]) -> Result<Zeroizing<[u8; 32]>> {
    let params = Params::new(65_536, 3, 4, Some(32)).map_err(|error| anyhow!("{error}"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0; 32]);
    argon
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|error| anyhow!("Could not derive a vault key: {error}"))?;
    Ok(key)
}

fn header_salt(bytes: &[u8]) -> Result<[u8; 16]> {
    ensure!(
        bytes.len() >= HEADER + TAG && bytes.len() <= MAX_FILE,
        "Invalid vault size."
    );
    ensure!(&bytes[..8] == MAGIC, "This file is not a Locknote vault.");
    ensure!(
        bytes[8] == VERSION,
        "This vault format version is unsupported."
    );
    Ok(bytes[9..25].try_into()?)
}

fn decode(bytes: &[u8], key: &[u8; 32]) -> Result<Notes> {
    header_salt(bytes)?;
    let tag_start = bytes.len() - TAG;
    let mut payload = Zeroizing::new(bytes[HEADER..tag_start].to_vec());
    XChaCha20Poly1305::new(key.into())
        .decrypt_in_place_detached(
            XNonce::from_slice(&bytes[25..HEADER]),
            &bytes[..HEADER],
            &mut payload,
            bytes[tag_start..].into(),
        )
        .map_err(|_| anyhow!("Incorrect passphrase or damaged vault."))?;
    serde_json::from_slice(&payload).context("Invalid note records in vault")
}

fn read_snapshot(path: &Path) -> Result<Vec<u8>> {
    let metadata = path
        .metadata()
        .context("Could not inspect the vault file")?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_FILE as u64,
        "Invalid vault file or size."
    );
    let file = File::open(path).context("Could not open the vault file")?;
    let metadata = file
        .metadata()
        .context("Could not inspect the vault file")?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_FILE as u64,
        "Invalid vault file or size."
    );
    let mut bytes = Vec::new();
    file.take((MAX_FILE + 1) as u64)
        .read_to_end(&mut bytes)
        .context("Could not read the vault file")?;
    header_salt(&bytes)?;
    Ok(bytes)
}

fn checked_path(path: &Path) -> Result<PathBuf> {
    let filename = path.file_name().context("Choose a vault filename.")?;
    let parent = path.parent().context("Choose a vault folder.")?;
    let folder = resolve_folder(parent)?;
    ensure!(folder.is_dir(), "Choose an existing folder.");
    Ok(folder.join(filename))
}

fn resolve_folder(folder: &Path) -> Result<PathBuf> {
    ensure!(
        folder.is_absolute(),
        "Choose an absolute path outside the source repository."
    );
    let path = canonical_folder(folder)?;
    ensure!(
        !path.ancestors().any(in_git_worktree),
        "Choose a folder outside a Git worktree."
    );
    Ok(path)
}

fn in_git_worktree(path: &Path) -> bool {
    let marker = path.join(".git");
    if marker.is_dir() {
        return marker.join("HEAD").is_file();
    }
    marker.is_file()
        && File::open(marker).is_ok_and(|mut file| {
            let mut prefix = [0; 8];
            file.read_exact(&mut prefix).is_ok() && &prefix == b"gitdir: "
        })
}

fn canonical_folder(folder: &Path) -> Result<PathBuf> {
    match folder.canonicalize() {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let name = folder.file_name().context("Invalid folder path")?;
            let parent = folder.parent().context("Invalid folder path")?;
            ensure!(
                folder.symlink_metadata().is_err(),
                "The destination contains a broken symlink."
            );
            Ok(canonical_folder(parent)?.join(name))
        }
        Err(error) => Err(error).context("Could not resolve the folder"),
    }
}

fn backup_path(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.extension()
            .is_some_and(|extension| extension == "locknote"),
        "Use the .locknote extension."
    );
    checked_path(path)
}

fn require_regular_if_present(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(metadata) => ensure!(
            metadata.is_file(),
            "Vault working files must be regular files."
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Could not inspect a vault working file"),
    }
    Ok(())
}

fn lock_writer(path: &Path) -> Result<(PathBuf, File)> {
    let path = checked_path(path)?;
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".lock");
    let lock_path = PathBuf::from(lock_name);
    require_regular_if_present(&path)?;
    require_regular_if_present(&lock_path)?;

    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options
        .open(lock_path)
        .context("Could not open the vault lock file")?;
    lock.try_lock()
        .context("Could not lock the vault. It may be open in another Locknote instance.")?;
    Ok((path, lock))
}

fn write_file(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    let folder = path.parent().context("Missing vault directory")?;
    let mut staged = Builder::new()
        .prefix("vault.locknote.tmp-")
        .tempfile_in(folder)
        .context("Could not create an encrypted working file")?;
    staged
        .write_all(bytes)
        .context("Could not write the encrypted snapshot")?;
    staged
        .as_file()
        .sync_all()
        .context("Could not sync the encrypted snapshot")?;
    if replace {
        staged
            .persist(path)
            .context("Could not replace the vault file")?;
    } else {
        staged
            .persist_noclobber(path)
            .context("Could not create vault or backup. The destination must be unused.")?;
    }
    #[cfg(unix)]
    File::open(folder)
        .and_then(|directory| directory.sync_all())
        .context(
            "The file is visible, but the directory could not be synced. Durability is uncertain.",
        )?;
    Ok(())
}
