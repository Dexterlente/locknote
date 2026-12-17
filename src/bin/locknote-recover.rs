use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{Result, bail};
use zeroize::Zeroizing;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if mode
        .as_deref()
        .is_some_and(|arg| arg == "--help" || arg == "-h")
    {
        println!("Usage: locknote-recover --verify VAULT | --stdout VAULT");
        return Ok(());
    }
    let Some((mode, path)) = mode.zip(args.next()) else {
        bail!("Usage: locknote-recover --verify VAULT | --stdout VAULT");
    };
    if (mode != "--verify" && mode != "--stdout") || args.next().is_some() {
        bail!("Usage: locknote-recover --verify VAULT | --stdout VAULT");
    }
    let passphrase = Zeroizing::new(rpassword::prompt_password("Vault passphrase: ")?);
    let notes = locknote::recover(&PathBuf::from(path), &passphrase)?;
    if mode == "--stdout" {
        let mut output = io::stdout().lock();
        serde_json::to_writer_pretty(&mut output, &notes)?;
        writeln!(output)?;
    } else {
        eprintln!("Vault verified ({} notes).", notes.notes.len());
    }
    Ok(())
}
