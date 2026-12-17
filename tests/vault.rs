use std::fs;

use anyhow::Result;
use locknote::{Note, Notes, Vault, recover};
use tempfile::tempdir;

const PASSPHRASE: &str = "synthetic orchard canoe starlight";

#[test]
fn locked_backup_copies_the_committed_file_without_a_passphrase() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("vault.locknote");
    let backup = root.path().join("backup.locknote");
    let vault = Vault::create(&path, PASSPHRASE)?;
    let mut note = Note::new();
    note.body = "This edit is still pending".into();
    let pending = vault.prepare_save(&Notes { notes: vec![note] })?;

    locknote::backup_locked(&path, &backup)?;
    assert_eq!(fs::read(&path)?, fs::read(&backup)?);
    assert_eq!(vault.id(), locknote::vault_id(&backup)?);
    assert!(recover(&backup, PASSPHRASE)?.notes.is_empty());
    assert!(locknote::backup_locked(&path, &backup).is_err());
    pending.commit()?;
    assert_ne!(fs::read(&path)?, fs::read(&backup)?);
    Ok(())
}

#[test]
fn encrypted_saves_and_backups_round_trip_without_the_gui() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("vault.locknote");
    let backup = root.path().join("backup.locknote");
    let restored = root.path().join("restored.locknote");
    let vault = Vault::create(&path, PASSPHRASE)?;
    let mut note = Note::new();
    note.title = "Synthetic title".into();
    note.body = "Unicode note 実験\nA second line.".into();
    let expected_title = note.title.clone();
    let expected_body = note.body.clone();
    let expected_id = note.id;
    let expected_created = note.created_at;
    let notes = Notes { notes: vec![note] };

    let pending = vault.prepare_save(&notes)?;
    assert!(recover(&path, PASSPHRASE)?.notes.is_empty());
    pending.commit()?;
    let first = fs::read(&path)?;
    vault.prepare_save(&notes)?.commit()?;
    let second = fs::read(&path)?;
    assert_ne!(&first[25..49], &second[25..49]);
    for secret in [
        expected_title.as_bytes(),
        expected_body.as_bytes(),
        PASSPHRASE.as_bytes(),
    ] {
        assert!(!second.windows(secret.len()).any(|window| window == secret));
    }
    assert!(Vault::open(&path, PASSPHRASE).is_err());
    vault.backup(&backup)?;
    assert!(vault.backup(&backup).is_err());
    assert_eq!(fs::read(&backup)?, second);

    drop(vault);
    let (opened, reopened) = Vault::open(&path, PASSPHRASE)?;
    assert_eq!(reopened.notes[0].id, expected_id);
    assert_eq!(reopened.notes[0].title, expected_title);
    assert_eq!(reopened.notes[0].body, expected_body);
    assert_eq!(reopened.notes[0].created_at, expected_created);
    drop(opened);
    assert!(Vault::restore(&path, &backup, PASSPHRASE).is_err());
    assert_eq!(fs::read(&path)?, second);
    let (_, imported) = Vault::restore(&restored, &backup, PASSPHRASE)?;
    assert_eq!(imported.notes[0].body, expected_body);
    assert_eq!(
        recover(&restored, PASSPHRASE)?.notes[0].title,
        expected_title
    );
    Ok(())
}

#[test]
fn rejects_wrong_password_corrupt_files_and_unsupported_versions() -> Result<()> {
    let root = tempdir()?;
    let vault_path = root.path().join("vault.locknote");
    let bad_path = root.path().join("corrupt.locknote");
    let vault = Vault::create(&vault_path, PASSPHRASE)?;
    assert!(vault.check_passphrase("wrong").is_err());
    assert!(recover(&vault_path, "wrong").is_err());

    let mut data = fs::read(&vault_path)?;
    data[25] ^= 1;
    fs::write(&bad_path, &data)?;
    assert!(recover(&bad_path, PASSPHRASE).is_err());
    data[8] = 99;
    fs::write(&bad_path, &data)?;
    assert!(
        recover(&bad_path, PASSPHRASE)
            .err()
            .unwrap()
            .to_string()
            .contains("version")
    );
    fs::write(&bad_path, &data[..12])?;
    assert!(recover(&bad_path, PASSPHRASE).is_err());
    fs::File::create(&bad_path)?.set_len(17 * 1024 * 1024)?;
    assert!(recover(&bad_path, PASSPHRASE).is_err());
    Ok(())
}

#[test]
fn failed_write_leaves_the_last_snapshot_recoverable() -> Result<()> {
    let root = tempdir()?;
    let folder = root.path().join("data");
    fs::create_dir(&folder)?;
    let path = folder.join("vault.locknote");
    let vault = Vault::create(&path, PASSPHRASE)?;
    let mut note = Note::new();
    note.body = "saved content".into();
    let mut notes = Notes { notes: vec![note] };
    vault.prepare_save(&notes)?.commit()?;
    notes.notes[0].body = "unsaved edit".into();
    let pending = vault.prepare_save(&notes)?;
    let moved = root.path().join("moved");
    #[cfg(unix)]
    {
        fs::rename(&folder, &moved)?;
        assert!(pending.commit().is_err());
        assert_eq!(
            recover(&moved.join("vault.locknote"), PASSPHRASE)?.notes[0].body,
            "saved content"
        );
        fs::rename(&moved, &folder)?;
    }
    #[cfg(not(unix))]
    {
        drop((pending, moved));
    }
    vault.prepare_save(&notes)?.commit()?;
    assert_eq!(recover(&path, PASSPHRASE)?.notes[0].body, "unsaved edit");
    Ok(())
}

#[test]
fn refuses_to_write_vaults_and_backups_into_a_git_worktree() -> Result<()> {
    let root = tempdir()?;
    let source = root.path().join("vault.locknote");
    let checkout = root.path().join("checkout");
    fs::create_dir(&checkout)?;
    fs::write(checkout.join(".git"), "gitdir: ../metadata")?;
    let private_file = checkout.join("copied.locknote");
    assert!(Vault::create(&private_file, PASSPHRASE).is_err());
    let vault = Vault::create(&source, PASSPHRASE)?;
    assert!(vault.backup(&private_file).is_err());
    assert!(!private_file.exists());
    Ok(())
}
