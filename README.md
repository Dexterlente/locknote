# Locknote

Locknote is a local-only Rust desktop app for private notes. One passphrase unlocks a collection of plain-text notes. The desktop app supports search, autosave, manual locking, inactivity locking, and encrypted backups. It works offline without accounts, sync, or telemetry.

## Run the desktop app

With Rust 1.89 or later installed, run this on Linux to install Locknote and its recovery tool and add an icon to your applications menu:

```sh
bash scripts/install-linux.sh
```

Then search for **Locknote** in the applications menu. The installer uses your local user directories and needs no `sudo`.

To run directly from the project:

```sh
cargo run --locked
```

Create a vault with a unique passphrase, or restore an existing encrypted backup from the welcome screen. Click **New note** to start writing. Changes autosave after one second of inactivity and at least every five seconds of continuous editing when the disk can keep up. **Save**, `Ctrl+S`, and `Cmd+S` request an immediate save. **Settings** shows the vault path, the auto-lock timeout, and encrypted backup controls.

## Where your notes live

| Platform | Default vault location |
| --- | --- |
| Linux | `~/.local/share/locknote/vault.locknote`, or `$XDG_DATA_HOME/locknote/vault.locknote` when a valid override is set |
| macOS | `~/Library/Application Support/locknote/vault.locknote` |
| Windows | `%LOCALAPPDATA%\locknote\vault.locknote` |

The path comes from the operating system's local app data directory, including when launched from a Git checkout. The app checks the resolved data and backup destinations for Git worktree markers, including through directory symlinks. The repo contains the source, dependency lockfile, docs, and synthetic test code. The vault, encrypted backups, working files, and the local auto-lock preference belong outside the checkout. The included `.gitignore` also covers filenames ending in `.locknote` and working files with a `.locknote.` infix.

The vault is encrypted before each disk write. Titles, note text, IDs, and timestamps are readable in the app while unlocked. The app keeps them out of its logs and writes no plaintext notes to disk. Clipboard contents, screen captures, swap, and other OS-managed artifacts can still expose data. Someone who copies the encrypted vault can make offline passphrase guesses, so use a long, unique passphrase.

Passphrase fields are masked when they open. Click the eye button to show or hide the field. Select **Remember passphrase on this device** before unlocking to save it to your operating system's keyring. The lock screen then fills the masked passphrase field automatically when the keyring is available. Click **Unlock** to open the vault or **Fill saved passphrase** to retry filling an empty field. Anyone who can use that unlocked keyring can open the vault. Use **Forget saved passphrase** to remove the stored copy. Locknote leaves the passphrase out of the vault, backups, and app settings.

## Backup and recovery

Choose **Save Backup…** on the lock screen and select a folder. Locknote copies the last saved encrypted vault to a new `.locknote` file in that folder. To include edits from the open editor, choose **Settings → Save Backup** and supply the full path to a new `.locknote` file. Locknote saves pending changes before copying the vault. On a fresh installation, choose **Restore an encrypted backup** and enter its path and original passphrase. Restore preserves any existing vault. A remembered passphrase is specific to the original computer's keyring.

You can verify or recover a file with the CLI alone. It prompts for the passphrase without echoing it.

```sh
cargo run --locked --no-default-features --bin locknote-recover -- --verify /path/to/vault.locknote
cargo run --locked --no-default-features --bin locknote-recover -- --stdout /path/to/vault.locknote
```

`--verify` checks the passphrase and file integrity without printing note content. `--stdout` prints **decrypted JSON** to standard output. If you redirect it to a file, keep that plaintext export private and outside your source repo. Without the original passphrase, the vault and its backups are insufficient for recovery.

## How saving and locking work

The desktop session keeps one writer lock on the stable sibling file `vault.locknote.lock`. It tracks edit revisions and commits one encrypted snapshot at a time. The snapshot goes to a private temporary file in the vault directory, which the app syncs before atomically replacing the vault. On Unix the app then syncs the containing directory. A directory sync error after replacement means the visible file may already be the new snapshot.

Manual lock, auto-lock, and normal window close hide the editor while pending changes are saved. If the save fails, you can retry, explicitly discard the unsaved edits, or enter the passphrase to return to editing. The pending session stays in memory during this incomplete lock. A successful lock drops the key and clears app-owned editor and search state. A forced exit may lose edits that never reached disk.

## Vault format, version 1

All offsets are zero-based. Use the exact header bytes as additional authenticated data.

| Byte offsets | Contents |
| --- | --- |
| 0–7 | ASCII `LOCKNOTE` |
| 8 | Binary format version `0x01` |
| 9–24 | 16-byte random salt, stable across saves of this vault |
| 25–48 | 24-byte random XChaCha20-Poly1305 nonce, freshly generated for each encrypted save |
| 49 through 17 bytes before EOF | Ciphertext with the same length as the UTF-8 JSON payload |
| Final 16 bytes | Poly1305 authentication tag |

Derive a 32-byte key with Argon2id version 0x13 using the exact UTF-8 passphrase bytes without normalization, the header salt, 65,536 KiB of memory, three iterations, and four lanes. Decrypt with XChaCha20-Poly1305 and validate the tag before parsing JSON. The maximum payload is 16 MiB. The JSON root object has a `notes` array. Each entry has `id` (UUID string), `title` and `body` (strings), and `created_at` and `updated_at` (integer UTC seconds since the Unix epoch).

## Checks

```sh
cargo test --locked
cargo test --locked --no-default-features
```
